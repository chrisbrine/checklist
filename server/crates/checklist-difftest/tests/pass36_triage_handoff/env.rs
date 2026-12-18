//! Core HTTPS MCP harness and shared query helpers for CL-665.

use super::bootstrap::{Team, enroll_team, seed_board};
use super::env_io::{build_tls_and_server, make_https_client};
pub(crate) use crate::identity_fixture::PROJECT;
use crate::{identity_fixture::Fixture, s3_stub::ObjectStack};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_store_identity::Credentials;
use reqwest::Client;
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) struct Env {
    pub(crate) fixture: Fixture,
    pub(crate) team: Team,
    pub(crate) origin: String,
    pub(crate) roots_pem: String,
    pub(crate) http: Client,
    _objects: ObjectStack,
    handle: JoinHandle<()>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Env {
    /// Start an isolated server when `CHECKLIST_TEST_DATABASE_URL` is set; skip cleanly if unset.
    pub(crate) async fn try_start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass36_triage_handoff skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = Fixture::new().await;
        seed_board(&fixture).await;
        let team = enroll_team(&fixture).await;
        let (roots_pem, objects, origin, handle) = build_tls_and_server(&fixture).await;
        let http = make_https_client(&roots_pem);
        Some(Self {
            fixture,
            team,
            origin,
            roots_pem,
            http,
            _objects: objects,
            handle,
        })
    }

    pub(crate) async fn ok(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        let res = self.rpc_tool(creds, tool, args).await;
        assert_ne!(
            res["isError"], true,
            "{tool} as {} failed: {res}",
            creds.issuer_id
        );
        res["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        let res = self.rpc_tool(creds, tool, args).await;
        assert_eq!(
            res["isError"], true,
            "{tool} as {} expected refusal: {res}",
            creds.issuer_id
        );
        res["structuredContent"].clone()
    }

    pub(crate) async fn err_code(&self, creds: &Credentials, tool: &str, args: Value) -> String {
        self.err(creds, tool, args).await["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn rpc_tool(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        let trust = Trust::PemRoots(self.roots_pem.as_bytes());
        let session = Server::new(&self.origin, trust)
            .unwrap()
            .session(&self.origin, &creds.access_token)
            .unwrap();
        let mut client = Mcp::new(session);
        let payload = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        let reply = client.exchange(payload).await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert!(reply.get("error").is_none(), "rpc error on {tool}: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn add_to_triage(&self, creds: &Credentials, triage_id: &str, task_id: &str) {
        let list = self
            .ok(
                creds,
                "triage_list",
                json!({"project_id": PROJECT, "triage_id": triage_id}),
            )
            .await;
        let rev = list["groups"][0]["revision"].as_i64().unwrap();
        let task = self
            .ok(
                creds,
                "task_get",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        self.ok(
            creds,
            "group_membership",
            json!({
                "project_id": PROJECT, "group_id": triage_id, "task_id": task_id,
                "action": "add", "expected_revision": rev, "expected_task_revision": task["revision"]
            }),
        )
        .await;
    }

    pub(crate) async fn link_prereq(
        &self,
        creds: &Credentials,
        task_id: &str,
        target_task_id: &str,
        required: bool,
    ) {
        let task = self
            .ok(
                creds,
                "task_get",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        self.ok(
            creds,
            "task_link",
            json!({
                "project_id": PROJECT, "task_id": task_id,
                "expected_revision": task["revision"], "action": "add",
                "relation": "depends_on", "target_task_id": target_task_id, "required": required
            }),
        )
        .await;
    }

    pub(crate) async fn claim_review(
        &self,
        creds: &Credentials,
        task_id: &str,
        rr_id: &str,
        manifest_id: &str,
    ) -> (String, String) {
        let ctx = self
            .ok(
                creds,
                "task_context",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        let data = self
            .ok(
                creds,
                "work_claim",
                json!({
                    "project_id": PROJECT, "task_id": task_id, "phase": "review",
                    "expected_revision": ctx["task"]["revision"],
                    "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
                }),
            )
            .await["data"]
            .clone();
        (
            data["id"].as_str().unwrap().to_owned(),
            data["claim_token"].as_str().unwrap().to_owned(),
        )
    }
}

pub(crate) fn find_task_row<'a>(arr: &'a Value, task_id: &str) -> &'a Value {
    arr.as_array()
        .unwrap()
        .iter()
        .find(|row| row["task_id"] == task_id)
        .unwrap_or_else(|| panic!("missing task_id {task_id} in {arr}"))
}
