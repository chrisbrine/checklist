//! Isolated disposable PostgreSQL 19 + HTTPS MCP + ObjectStack harness for CL-662.

pub(crate) use super::harness_bootstrap::{
    TASK_BULK, TASK_CORE, TASK_HANDOFF, TASK_REVIEW, TRIAGE_ID,
};
use super::{
    catalog::CatalogSnapshot,
    harness_bootstrap::{
        assert_live_catalog_invariants, enroll_all_roles, enroll_machine, seed_board,
        union_capabilities,
    },
};
use crate::{
    identity_fixture::{Fixture, Key, PROJECT},
    pass36_https::{make_tls, spawn_https, wait_transfer_closed},
    s3_stub::ObjectStack,
};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_client_transport::mcp::{PROTOCOL, instructions};
use checklist_domain::{
    authority::{Access, FILE_SCOPE_PURPOSE, FileScope, FileScopeReport, SignedFileScopes},
    identity::{BrokerBinding, Digest},
};
use checklist_store_identity::Credentials;
use reqwest::{Certificate, Client, Method, StatusCode};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) struct SkillCatalogEnv {
    pub(crate) fixture: Fixture,
    pub(crate) machine_key: Key,
    pub(crate) machine: Credentials,
    pub(crate) base_binding: BrokerBinding,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) role_worker: Credentials,
    pub(crate) role_reviewer: Credentials,
    pub(crate) role_coordinator: Credentials,
    pub(crate) origin: String,
    roots_pem: String,
    http: Client,
    _objects: ObjectStack,
    task: JoinHandle<()>,
}

impl Drop for SkillCatalogEnv {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SkillCatalogEnv {
    /// Start an isolated server when `CHECKLIST_TEST_DATABASE_URL` is set; return `None`
    /// cleanly when unset so offline unit and negative-fixture tests still pass.
    pub(crate) async fn try_start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass36_skill_catalog PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = Fixture::new().await;
        seed_board(&fixture).await;
        let all_caps = union_capabilities();
        let (machine_key, machine, base_binding) = enroll_machine(&fixture, &all_caps).await;
        let [
            worker_a,
            worker_b,
            role_worker,
            role_reviewer,
            role_coordinator,
        ] = enroll_all_roles(&fixture, (&machine_key, &machine, &base_binding)).await;
        let (roots_pem, tls) = make_tls().await;
        let objects = ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, task) = spawn_https(&fixture, &objects, tls).await;
        let http = Client::builder()
            .no_proxy()
            .add_root_certificate(Certificate::from_pem(roots_pem.as_bytes()).unwrap())
            .build()
            .unwrap();
        Some(Self {
            fixture,
            machine_key,
            machine,
            base_binding,
            worker_a,
            worker_b,
            role_worker,
            role_reviewer,
            role_coordinator,
            origin,
            roots_pem,
            http,
            _objects: objects,
            task,
        })
    }

    pub(crate) fn mcp(&self, creds: &Credentials) -> Mcp {
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots_pem.as_bytes())).unwrap();
        Mcp::new(srv.session(&self.origin, &creds.access_token).unwrap())
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let res = self.call_tool(mcp, tool, args).await;
        assert_ne!(res["isError"], true, "{tool} failed unexpectedly: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let res = self.call_tool(mcp, tool, args).await;
        assert_eq!(res["isError"], true, "{tool} expected refusal: {res}");
        res["structuredContent"].clone()
    }

    async fn call_tool(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let reply = mcp
            .exchange(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": tool, "arguments": args}
            }))
            .await;
        assert!(reply.get("error").is_none(), "rpc error on {tool}: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn list_tools(&self, creds: &Credentials) -> Vec<Value> {
        let mut mcp = self.mcp(creds);
        let reply = mcp
            .exchange(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
            .await;
        assert!(
            reply.get("error").is_none(),
            "tools/list rpc error: {reply}"
        );
        reply["result"]["tools"].as_array().unwrap().clone()
    }

    /// Perform live protected `/mcp` handshake check + per-role `tools/list` queries and validate live catalog invariants.
    pub(crate) async fn fetch_live_catalog(&self) -> CatalogSnapshot {
        self.verify_protected_mcp_handshake().await;
        let combined = self.list_tools(&self.worker_a).await;
        let worker = self.list_tools(&self.role_worker).await;
        let reviewer = self.list_tools(&self.role_reviewer).await;
        let coordinator = self.list_tools(&self.role_coordinator).await;
        assert_live_catalog_invariants(&combined, &worker, &reviewer, &coordinator);
        CatalogSnapshot::from_live_lists(
            instructions::session_instructions(false),
            &combined,
            vec![
                ("worker", worker),
                ("reviewer", reviewer),
                ("coordinator", coordinator),
            ],
        )
    }

    async fn post_mcp(&self, method: &str, body: Value) -> reqwest::Response {
        self.http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&self.worker_a.access_token)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL)
            .header("mcp-method", method)
            .body(body.to_string())
            .send()
            .await
            .unwrap()
    }

    async fn verify_protected_mcp_handshake(&self) {
        // Production `protect_mcp` accepts modern stateless MCP (2026-07-28) and rejects HTTP
        // `initialize` (handled locally by the stdio shim using `instructions::session_instructions`).
        let init_body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "cl662", "version": "1"}}
        });
        let legacy_init = self.post_mcp("initialize", init_body).await;
        assert_eq!(
            legacy_init.status(),
            StatusCode::BAD_REQUEST,
            "protect_mcp must refuse HTTP initialize"
        );
        let ping_body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "ping",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL,
                    "io.modelcontextprotocol/clientInfo": {"name": "cl662", "version": "1"},
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        });
        let ping = self.post_mcp("ping", ping_body).await;
        assert_eq!(ping.status(), StatusCode::OK, "protected MCP ping failed");
        let parsed: Value = serde_json::from_slice(&ping.bytes().await.unwrap()).unwrap();
        assert!(parsed.get("error").is_none(), "ping error: {parsed}");
    }

    pub(crate) async fn raw_http_mcp(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        extra_meta: Value,
    ) -> (StatusCode, Value) {
        let mut meta = extra_meta;
        meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        let body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": meta}
        });
        let resp = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&creds.access_token)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL)
            .header("mcp-method", "tools/call")
            .header("mcp-name", tool)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let parsed: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, parsed["result"].clone())
    }

    pub(crate) async fn scoped_claim_mcp(
        &self,
        creds: &Credentials,
        task_id: &str,
        expected_revision: i64,
        direction_cursor: &str,
        scope_path: &str,
    ) -> Value {
        let (adm, binding, _) = self
            .fixture
            .service
            .mint_for_file_scopes(&creds.access_token, None)
            .await
            .unwrap();
        let storage = "fleet-ext4-0000000000000036";
        let canonical = format!("/approved/{scope_path}");
        let report = FileScopeReport {
            binding,
            root: "/approved".into(),
            storage: storage.into(),
            files: vec![FileScope {
                storage_id: storage.into(),
                canonical_path: canonical.clone(),
                declared_path: canonical,
                access: Access::Write,
            }],
        };
        let signed_args = json!({
            "task_id": task_id,
            "expected_revision": expected_revision,
            "direction_cursor": direction_cursor,
            "file_scopes": [{"path": scope_path, "access": "write"}],
        });
        let proof = self.sign_file_scope_proof(&signed_args, &adm, report);
        let mut wire_args = signed_args;
        wire_args["project_id"] = json!(PROJECT);
        wire_args["command_id"] = json!(adm.command_id.to_string());
        let meta = json!({
            "checklist/command-admission": adm.proof(),
            "checklist/file-scope-proof": proof,
        });
        let (status, result) = self
            .raw_http_mcp(creds, "work_claim", wire_args, meta)
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_ne!(
            result["isError"], true,
            "scoped work_claim failed: {result}"
        );
        result["structuredContent"].clone()
    }

    fn sign_file_scope_proof(
        &self,
        args: &Value,
        adm: &checklist_store_admission::Admission,
        report: FileScopeReport,
    ) -> Value {
        let id = self.fixture.store.identity();
        let cmd = adm.command_id.as_uuid();
        let nonce = adm.proof().strip_prefix("v1.").unwrap();
        let expires_at = (OffsetDateTime::now_utc() + time::Duration::seconds(30))
            .replace_nanosecond(0)
            .unwrap()
            .format(&Rfc3339)
            .unwrap();
        let payload_sha256 = report.payload(args.as_object().unwrap()).unwrap();
        let env: checklist_domain::identity::Envelope = serde_json::from_value(json!({
            "v": 1, "purpose": FILE_SCOPE_PURPOSE,
            "server_id": id.server_id, "incarnation": id.incarnation,
            "origin": self.origin, "issuer_id": self.machine.issuer_id,
            "issuer_generation": self.machine.issuer_generation,
            "challenge_id": cmd, "challenge_nonce": nonce, "expires_at": expires_at,
            "method": "work_claim", "project_id": PROJECT, "command_id": cmd,
            "payload_sha256": payload_sha256
        }))
        .unwrap();
        json!(SignedFileScopes {
            signature: self.machine_key.sign(&env),
            expires_at: env.expires_at,
            report,
        })
    }

    pub(crate) async fn folder_bind(&self, body: &Value) -> (StatusCode, Value) {
        let resp = self
            .http
            .post(format!("{}/v1/auth/container-workspaces", self.origin))
            .bearer_auth(&self.machine.access_token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let val: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, val)
    }

    pub(crate) async fn upload_attachment(
        &self,
        creds: &Credentials,
        mcp: &mut Mcp,
        task_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> (String, String) {
        let sha = Digest::hash(bytes).to_string();
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots_pem.as_bytes())).unwrap();
        let adm = srv
            .session(&self.origin, &creds.access_token)
            .unwrap()
            .admit()
            .await
            .unwrap();
        let body = json!({"task_id": task_id, "kind": "attachment", "name": name, "size": bytes.len(), "sha256": sha});
        let resp = self
            .http
            .post(format!("{}/v1/projects/{PROJECT}/uploads", self.origin))
            .bearer_auth(&creds.access_token)
            .header("checklist-command-id", adm.command_id.to_string())
            .header("checklist-command-admission", adm.proof())
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve failed");
        let res: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        let upload_id = res["data"]["upload_id"].as_str().unwrap().to_owned();
        let transfer = &res["data"]["transfer"];
        let mut put = self
            .http
            .request(Method::PUT, transfer["url"].as_str().unwrap());
        for (k, v) in transfer["headers"].as_object().unwrap() {
            put = put.header(k, v.as_str().unwrap());
        }
        assert_eq!(
            put.body(bytes.to_vec()).send().await.unwrap().status(),
            StatusCode::OK
        );
        wait_transfer_closed(&self.fixture.pool, Uuid::parse_str(&upload_id).unwrap()).await;
        let added = self
            .ok(
                mcp,
                "attachment_add",
                json!({
                    "project_id": PROJECT, "task_id": task_id, "staged_upload": upload_id,
                    "name": name, "mode": "managed", "expected_sha256": sha
                }),
            )
            .await;
        (added["data"]["id"].as_str().unwrap().to_owned(), sha)
    }
}
