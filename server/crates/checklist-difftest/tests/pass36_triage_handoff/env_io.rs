//! HTTPS server startup, signed file-scope MCP claims, and ObjectStack uploads for CL-665.

use super::bootstrap::{STORAGE_ID, WORKSPACE_ROOT};
use super::env::{Env, PROJECT, Value, json};
use crate::identity_fixture::{Fixture, Key};
use crate::pass36_https::{make_tls, spawn_https, wait_transfer_closed};
use crate::s3_stub::ObjectStack;
use checklist_client_transport::mcp::PROTOCOL;
use checklist_domain::{
    authority::{Access, FILE_SCOPE_PURPOSE, FileScope, FileScopeReport, SignedFileScopes},
    identity::{Audience, Digest, Envelope},
};
use checklist_store_admission::Admission;
use checklist_store_identity::Credentials;
use reqwest::{Certificate, Client, Method, StatusCode};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(super) async fn build_tls_and_server(
    fixture: &Fixture,
) -> (String, ObjectStack, String, JoinHandle<()>) {
    let (ca_pem, tls) = make_tls().await;
    let objects = ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
    let (origin, handle) = spawn_https(fixture, &objects, tls).await;
    (ca_pem, objects, origin, handle)
}

pub(super) fn make_https_client(ca_pem: &str) -> Client {
    let root = Certificate::from_pem(ca_pem.as_bytes()).unwrap();
    Client::builder()
        .no_proxy()
        .add_root_certificate(root)
        .build()
        .unwrap()
}

impl Env {
    pub(crate) async fn scoped_claim_ok(
        &self,
        creds: &Credentials,
        task_id: &str,
        scopes: &[(&str, Access)],
        lanes: Value,
    ) -> (String, String) {
        let res = self.scoped_claim_raw(creds, task_id, scopes, lanes).await;
        assert_ne!(res["isError"], true, "scoped claim {task_id} failed: {res}");
        let data = &res["structuredContent"]["data"];
        (
            data["id"].as_str().unwrap().to_owned(),
            data["claim_token"].as_str().unwrap().to_owned(),
        )
    }

    pub(crate) async fn scoped_claim_err_code(
        &self,
        creds: &Credentials,
        task_id: &str,
        scopes: &[(&str, Access)],
        lanes: Value,
    ) -> String {
        let res = self.scoped_claim_raw(creds, task_id, scopes, lanes).await;
        assert_eq!(
            res["isError"], true,
            "scoped claim {task_id} expected error: {res}"
        );
        res["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn scoped_claim_raw(
        &self,
        creds: &Credentials,
        task_id: &str,
        scopes: &[(&str, Access)],
        lanes: Value,
    ) -> Value {
        let ctx = self
            .ok(
                creds,
                "task_context",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        let (wire_scopes, files) = build_file_scopes(scopes);
        let signed = json!({
            "task_id": task_id, "phase": "implementation",
            "expected_revision": ctx["task"]["revision"],
            "direction_cursor": ctx["direction_cursor"],
            "file_scopes": wire_scopes, "lane_scopes": lanes,
        });
        self.scoped_mcp_raw(creds, &self.team.codex_host, "work_claim", signed, files)
            .await
    }

    pub(crate) async fn scoped_mcp_raw(
        &self,
        creds: &Credentials,
        host: &(Key, Credentials),
        tool: &str,
        signed: Value,
        files: Vec<FileScope>,
    ) -> Value {
        let (adm, binding, _) = self
            .fixture
            .service
            .mint_for_file_scopes(&creds.access_token, None)
            .await
            .unwrap();
        let report = FileScopeReport {
            binding,
            root: WORKSPACE_ROOT.into(),
            storage: STORAGE_ID.into(),
            files,
        };
        let proof = self.sign_scope_proof(host, tool, &signed, &adm, report);
        let mut wire = signed;
        wire["project_id"] = json!(PROJECT);
        wire["command_id"] = json!(adm.command_id.to_string());
        let meta = json!({
            "checklist/command-admission": adm.proof(),
            "checklist/file-scope-proof": proof,
        });
        self.raw_http_mcp(creds, tool, wire, meta).await
    }

    pub(crate) async fn upload_attachment(
        &self,
        creds: &Credentials,
        task_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> (String, String) {
        let sha = Digest::hash(bytes).to_string();
        let adm = self
            .fixture
            .service
            .mint(&creds.access_token, Audience::Agent)
            .await
            .unwrap();
        let cmd_id = adm.command_id.to_string();
        let reserved = self
            .reserve_upload(
                creds,
                (&cmd_id, adm.proof()),
                task_id,
                (name, bytes.len(), &sha),
            )
            .await;
        let upload_id = reserved["data"]["upload_id"].as_str().unwrap().to_owned();
        self.put_transfer(&reserved["data"]["transfer"], bytes)
            .await;
        wait_transfer_closed(&self.fixture.pool, Uuid::parse_str(&upload_id).unwrap()).await;
        let attach_args = json!({
            "mode": "managed",
            "expected_sha256": sha,
            "name": name,
            "staged_upload": upload_id,
            "task_id": task_id,
            "project_id": PROJECT
        });
        let resp = self.ok(creds, "attachment_add", attach_args).await;
        let attachment_id = resp["data"]["id"].as_str().unwrap().to_owned();
        (attachment_id, sha)
    }

    async fn reserve_upload(
        &self,
        creds: &Credentials,
        (cmd_id, proof): (&str, &str),
        task_id: &str,
        (name, size, sha): (&str, usize, &str),
    ) -> Value {
        let payload = serde_json::to_vec(&json!({
            "task_id": task_id, "kind": "attachment", "name": name, "size": size, "sha256": sha
        }))
        .unwrap();
        let url = format!("{}/v1/projects/{PROJECT}/uploads", self.origin);
        let resp = self
            .http
            .post(url)
            .bearer_auth(&creds.access_token)
            .header("checklist-command-id", cmd_id)
            .header("checklist-command-admission", proof)
            .header("content-type", "application/json")
            .body(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve failed");
        serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap()
    }

    async fn put_transfer(&self, transfer: &Value, bytes: &[u8]) {
        let mut req = self
            .http
            .request(Method::PUT, transfer["url"].as_str().unwrap());
        for (k, v) in transfer["headers"].as_object().unwrap() {
            req = req.header(k, v.as_str().unwrap());
        }
        assert_eq!(
            req.body(bytes.to_vec()).send().await.unwrap().status(),
            StatusCode::OK
        );
    }

    async fn raw_http_mcp(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        mut meta: Value,
    ) -> Value {
        meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        let bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": meta}
        }))
        .unwrap();
        let mut req = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&creds.access_token);
        for (k, v) in [
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", PROTOCOL),
            ("mcp-method", "tools/call"),
            ("mcp-name", tool),
        ] {
            req = req.header(k, v);
        }
        let resp = req.body(bytes).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "MCP HTTP error");
        let parsed: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        assert!(parsed.get("error").is_none(), "MCP RPC error: {parsed}");
        parsed["result"].clone()
    }

    fn sign_scope_proof(
        &self,
        (machine_key, machine): &(Key, Credentials),
        method: &str,
        args: &Value,
        adm: &Admission,
        report: FileScopeReport,
    ) -> Value {
        let store_id = self.fixture.store.identity();
        let command_id = adm.command_id.as_uuid();
        let challenge_nonce = adm.proof().strip_prefix("v1.").unwrap().to_owned();
        let exp_unix = OffsetDateTime::now_utc().unix_timestamp() + 30;
        let expires_at = OffsetDateTime::from_unix_timestamp(exp_unix)
            .unwrap()
            .format(&Rfc3339)
            .unwrap();
        let payload_sha256 = report.payload(args.as_object().unwrap()).unwrap();
        let envelope = Envelope {
            v: 1,
            purpose: FILE_SCOPE_PURPOSE.to_owned(),
            server_id: store_id.server_id,
            incarnation: store_id.incarnation,
            origin: self.origin.clone(),
            issuer_id: machine.issuer_id.clone(),
            issuer_generation: machine.issuer_generation.clone(),
            challenge_id: command_id,
            challenge_nonce,
            expires_at: expires_at.clone(),
            method: method.to_owned(),
            project_id: Some(PROJECT.to_owned()),
            command_id,
            payload_sha256,
        };
        json!(SignedFileScopes {
            signature: machine_key.sign(&envelope),
            expires_at,
            report,
        })
    }
}

pub(crate) fn build_file_scopes(scopes: &[(&str, Access)]) -> (Vec<Value>, Vec<FileScope>) {
    let mut wire = Vec::with_capacity(scopes.len());
    let mut files = Vec::with_capacity(scopes.len());
    for &(rel, access) in scopes {
        let access_str = if matches!(access, Access::Read) {
            "read"
        } else {
            "write"
        };
        let canonical = format!("{WORKSPACE_ROOT}/{rel}");
        wire.push(json!({"path": rel, "access": access_str}));
        files.push(FileScope {
            storage_id: STORAGE_ID.into(),
            canonical_path: canonical.clone(),
            declared_path: canonical,
            access,
        });
    }
    (wire, files)
}
