pub mod reference;

use crate::identity_fixture::{
    Fixture, Key, RECOVERY_TEST_KEY, command_digest, machine_approval, native_binding, pair,
    sign_command,
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_client::{commands, transport::Trust};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, Envelope, KeyPurpose, MachineApproval, Permission,
    encode_secret,
};
use checklist_objects::{
    backend::BucketNames,
    transfer_edge::{Authority, Edge},
};
use checklist_store::identity::Credentials;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Once},
    time::Duration,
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
    pub async fn start() -> Self {
        let binary = required_path("CHECKLIST_3I_SERVER");
        report_binary(&binary);
        let scratch = required_path("CHECKLIST_3I_SCRATCH");
        assert!(
            env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
            "3I requires a disposable PostgreSQL fixture"
        );
        let garage: SocketAddr = env::var("CHECKLIST_TEST_S3_ADDR")
            .expect("3I requires a disposable Garage fixture")
            .parse()
            .expect("Garage fixture address");
        assert!(garage.ip().is_loopback());
        assert!(scratch.is_dir(), "3I scratch directory must already exist");

        let db = Fixture::new().await;
        let directory = scratch.join(format!("3i-{}", Uuid::new_v4()));
        fs::create_dir(&directory).expect("create a disposable 3I directory");

        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let certificate_authority =
            CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap())
                .expect("create synthetic TLS root");
        let key = KeyPair::generate().expect("create synthetic server key");
        let cert = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &certificate_authority)
            .expect("sign disposable server certificate");
        let ca = certificate_authority.pem();
        let cert_file = put(&directory, "tls-cert.pem", cert.pem());
        let key_file = put(&directory, "tls-key.pem", key.serialize_pem());

        let client = TcpListener::bind("127.0.0.1:0").expect("reserve a loopback client port");
        let operator = TcpListener::bind("127.0.0.1:0").expect("reserve a loopback operator port");
        let client_addr = client.local_addr().expect("loopback client address");
        let operator_addr = operator.local_addr().expect("loopback operator address");
        let origin = format!("https://{client_addr}");
        let edge_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve a separate disposable transfer listener");
        let transfer_origin = format!("https://{}", edge_listener.local_addr().unwrap());

        let mut dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").expect("fixture DSN"))
            .expect("parse fixture DSN");
        assert_eq!(dsn.host_str(), Some("127.0.0.1"));
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&db.pool)
            .await
            .expect("fixture database name");
        assert!(name.starts_with("identity_"));
        // The disposable PostgreSQL listener uses trust. The production config
        // still requires the password slot to be populated.
        dsn.set_password(Some("synthetic-fixture")).unwrap();
        dsn.set_path(&name);
        dsn.set_query(None);
        let identity = db.store.identity();
        let authority =
            Authority::connect(dsn.as_str(), identity.server_id, identity.incarnation, None)
                .await
                .expect("production edge authority in the disposable database");
        let config = RustlsConfig::from_pem_file(&cert_file, &key_file)
            .await
            .expect("fixture edge TLS");
        let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
        let edge = Arc::new(
            Edge::new(
                authority,
                garage,
                &transfer_origin,
                buckets,
                config.get_inner().as_ref().clone(),
            )
            .expect("production transfer edge"),
        );
        let edge_task = EdgeTask(tokio::spawn(async move {
            while let Ok((socket, _)) = edge_listener.accept().await {
                edge.accept(socket);
            }
        }));

        let mut command = Command::new(binary);
        command
            .env_clear()
            .env("CHECKLIST_SERVER_PROFILE", "tls")
            .env("CHECKLIST_SERVER_LISTEN_ADDR", client_addr.to_string())
            .env(
                "CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR",
                operator_addr.to_string(),
            )
            .env("CHECKLIST_SERVER_AUTHORITY", client_addr.to_string())
            .env("CHECKLIST_SERVER_ORIGIN", &origin)
            .env("CHECKLIST_SERVER_SERVER_ID", identity.server_id.to_string())
            .env(
                "CHECKLIST_SERVER_STORE_INCARNATION",
                identity.incarnation.to_string(),
            )
            .env("CHECKLIST_SERVER_TRANSFER_ORIGIN", &transfer_origin)
            .env("CHECKLIST_SERVER_TLS_CERTIFICATE_FILE", cert_file)
            .env("CHECKLIST_SERVER_TLS_KEY_FILE", key_file)
            .env(
                "CHECKLIST_SERVER_DATABASE_URL_FILE",
                put(&directory, "postgres", dsn.as_str()),
            )
            .env("CHECKLIST_SERVER_S3_ENDPOINT", format!("http://{garage}"))
            .env("CHECKLIST_SERVER_S3_BUCKET", "checklist-managed")
            .env(
                "CHECKLIST_SERVER_S3_ACCESS_KEY_FILE",
                required_path("CHECKLIST_3I_S3_ACCESS_FILE"),
            )
            .env(
                "CHECKLIST_SERVER_S3_SECRET_KEY_FILE",
                required_path("CHECKLIST_3I_S3_SECRET_FILE"),
            )
            .env(
                "CHECKLIST_SERVER_IDENTITY_KEY_FILE",
                put(
                    &directory,
                    "fixture-identity",
                    encode_secret(RECOVERY_TEST_KEY),
                ),
            )
            .env(
                "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
                put(&directory, "fixture-admission", encode_secret(&[53; 32])),
            )
            .env(
                "CHECKLIST_SERVER_CURSOR_KEY_FILE",
                put(&directory, "fixture-cursor", encode_secret(&[18; 32])),
            )
            .env("CHECKLIST_SERVER_WORK_DIR", &directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // The production binary binds the ports. On the warm runner the gate
        // serializes port reservation to avoid a race with its own test cases.
        drop((client, operator));
        let client = Client::builder()
            .tls_certs_only([reqwest::Certificate::from_pem(ca.as_bytes()).expect("fixture CA")])
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(2))
            .read_timeout(Duration::from_secs(25))
            .build()
            .expect("create trusted test HTTPS client");
        let operator_origin = format!("http://{operator_addr}");
        let child = Self::start_http(&mut command, &client, &origin, &operator_origin).await;
        Self {
            db,
            directory,
            origin,
            transfer_origin,
            client,
            ca,
            server_command: command,
            operator_origin,
            child,
            _edge: edge_task,
        }
    }

    pub async fn restart_http_in_place(&mut self) {
        self.stop_http();
        self.child = Self::start_http(
            &mut self.server_command,
            &self.client,
            &self.origin,
            &self.operator_origin,
        )
        .await;
    }

    pub fn stop_http(&mut self) {
        self.child.stop().expect("stop the exact assembled server");
    }

    pub async fn start_http_on_recovered_primary(&mut self, mut dsn: Url, key: &[u8; 32]) {
        assert!(
            self.child.0.try_wait().unwrap().is_some(),
            "old issuer is still running"
        );
        assert_eq!(dsn.host_str(), Some("127.0.0.1"));
        dsn.set_password(Some("synthetic-fixture")).unwrap();
        dsn.set_query(None);
        let identity = self.db.store.identity();
        self.server_command
            .env(
                "CHECKLIST_SERVER_STORE_INCARNATION",
                identity.incarnation.to_string(),
            )
            .env(
                "CHECKLIST_SERVER_DATABASE_URL_FILE",
                put(&self.directory, "postgres-recovered", dsn.as_str()),
            )
            .env(
                "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
                put(
                    &self.directory,
                    "fixture-admission-recovered",
                    encode_secret(key),
                ),
            );
        self.child = Self::start_http(
            &mut self.server_command,
            &self.client,
            &self.origin,
            &self.operator_origin,
        )
        .await;
    }

    async fn start_http(
        command: &mut Command,
        client: &Client,
        origin: &str,
        operator_origin: &str,
    ) -> ServerProcess {
        let mut child = ServerProcess(command.spawn().expect("launch the assembled server"));
        let readiness = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .expect("local operator readiness client");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                assert!(
                    child
                        .0
                        .try_wait()
                        .expect("assembled process status")
                        .is_none(),
                    "assembled server exited before becoming ready"
                );
                let client_ready = client
                    .get(format!("{origin}/healthz"))
                    .send()
                    .await
                    .is_ok_and(|reply| reply.status() == StatusCode::OK);
                let operator_ready = readiness
                    .get(format!("{operator_origin}/readyz"))
                    .send()
                    .await
                    .is_ok_and(|reply| reply.status() == StatusCode::OK);
                if client_ready && operator_ready {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("assembled server readiness deadline");
        child
    }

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
        let target = key.target(key_id, KeyPurpose::MachineAttestation);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let method = "POST /v1/auth/machines/enrollments";
        let signed = sign_command(
            &self.db,
            method,
            None,
            &json!({
                "purpose":purpose, "target":target, "machine":machine,
            }),
        )
        .await;
        let approval = self
            .db
            .service
            .approve_enrollment(
                &self.db.owner.access_token,
                signed.mutation(),
                target,
                Some(machine),
                purpose,
            )
            .await
            .expect("approve synthetic machine binding")
            .1
            .expect("machine enrollment receipt");
        let credentials = pair(&self.db.service, Audience::Machine, &approval, &key).await;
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
        let operation = body["operation_id"]
            .as_str()
            .expect("original operation ID");
        let terminal = self.wait_operation(caller, operation, project, "20").await;
        assert_eq!(
            terminal["wait"]["finished"], true,
            "operation wait must report terminal state, state={}, error={}",
            terminal["data"]["state"], terminal["error"]["code"]
        );
        assert_eq!(terminal["command_id"], body["command_id"]);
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
    ) -> Value {
        let mut query = vec![("wait_seconds", seconds)];
        if let Some(project) = project {
            query.push(("project_id", project));
        }
        let response =
            send(self.get_query(&format!("/v1/operations/{operation}/wait"), caller, &query)).await;
        serde_json::from_slice(&response_bytes(response).await).expect("JSON operation reply")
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
            admission.id,
            Some(&admission.proof),
        )
    }

    pub fn command_with_proof(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        caller: &Credentials,
        id: Uuid,
        proof: Option<&str>,
    ) -> RequestBuilder {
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
    request.send().await.unwrap_or_else(|error| {
        let path = error.url().map_or("unknown route", Url::path);
        assert!(
            !error.is_timeout(),
            "{path}: disposable 3I request timed out"
        );
        panic!("{path}: disposable 3I request failed");
    })
}

pub async fn json_response(
    request: RequestBuilder,
    status: StatusCode,
) -> (header::HeaderMap, Value) {
    response_json(send(request).await, status).await
}

pub async fn response_json(reply: Response, status: StatusCode) -> (header::HeaderMap, Value) {
    let actual = reply.status();
    let path = reply.url().path().to_owned();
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
    let path = reply.url().path().to_owned();
    let limit = commands::FRAME_BYTES;
    assert!(
        reply.content_length().is_none_or(|n| n <= limit as u64),
        "{path}: response exceeds {limit} bytes"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.expect("read fixture response chunk") {
        assert!(
            chunk.len() <= limit - bytes.len(),
            "{path}: response exceeds {limit} bytes"
        );
        bytes.extend_from_slice(&chunk);
    }
    bytes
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
