//! A disposable PostgreSQL 19 board served over loopback HTTPS with the ObjectStack transfer
//! edge, and the enrolled container sessions that work on it (CL-663).

use crate::suite_pass36_worker_resume::agent::{Agent, Trace};
use crate::suite_pass36_worker_resume::identity_fixture::{Fixture, Key, PROJECT, approve_bound_workspace, native_binding};
use crate::suite_pass36_worker_resume::pass36_https::{make_tls, spawn_https, wait_transfer_closed};
use crate::suite_pass36_worker_resume::s3_stub::ObjectStack;
use checklist_client::commands::{Server, mcp::Mcp};
use checklist_client::transport::Trust;
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Certificate, Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Tools the approved container workspace grants. `human_request_answer` is never among them.
const CAPS: &[&str] = &[
    "service_info",
    "my_work",
    "epic_list",
    "task_create",
    "task_get",
    "task_edit",
    "task_context",
    "work_claim",
    "work_checkpoint",
    "work_resume",
    "work_takeover",
    "work_submit_prepare",
    "work_validate",
    "work_submit",
    "human_request_create",
    "human_request_get",
    "session_inbox",
    "message_ack",
    "attachment_add",
    "review_context",
    "review_prepare_assessment",
    "review_evidence_add",
    "review_record",
    "command_status",
];

/// Name and bytes for one managed proof attachment uploaded through the transfer edge.
pub(crate) struct ProofBytes<'a> {
    pub(crate) name: &'a str,
    pub(crate) bytes: &'a [u8],
}

pub(crate) struct Board {
    pub(crate) fixture: Fixture,
    pub(crate) origin: String,
    pub(crate) http: Client,
    pub(crate) trace: Trace,
    roots: String,
    machine_key: Key,
    machine: Credentials,
    _objects: ObjectStack,
    server: JoinHandle<()>,
}

impl Drop for Board {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Board {
    pub(crate) async fn open() -> Self {
        let fixture = Fixture::new().await;
        seed_board(&fixture).await;
        let machine_key = Key::new();
        let approval = approve_bound_workspace(&binding("w36-approval"), Permission::Write);
        let target = machine_key.target("w36-container-host", KeyPurpose::MachineAttestation);
        let machine = fixture
            .enroll_machine_target(&machine_key, target, approval)
            .await;
        let (roots, tls) = make_tls().await;
        let objects = ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, server) = spawn_https(&fixture, &objects, tls).await;
        let root = Certificate::from_pem(roots.as_bytes()).unwrap();
        let http = Client::builder()
            .no_proxy()
            .add_root_certificate(root)
            .build()
            .unwrap();
        let trace = Trace::default();
        let _objects = objects;
        Self {
            fixture,
            origin,
            http,
            trace,
            roots,
            machine_key,
            machine,
            _objects,
            server,
        }
    }

    /// Enroll one container conversation through the machine host's signed attestation.
    pub(crate) async fn session(&self, conversation: &str) -> Credentials {
        let binding = binding(conversation);
        let host = (&self.machine_key, &self.machine);
        self.fixture.agent(host.0, host.1, &binding).await
    }

    /// A new installed-client connection for a session: no state survives from any earlier one.
    pub(crate) fn connect(&self, label: &str, caller: &Credentials) -> Agent {
        Agent::new(label, Mcp::new(self.client(caller)), self.trace.clone())
    }

    pub(crate) fn client(&self, caller: &Credentials) -> checklist_client::commands::Session {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        server.session(&self.origin, &caller.access_token).unwrap()
    }

    /// Stage bytes through the upload route and the transfer edge, then attach them as managed
    /// proof with `attachment_add`. Returns the attachment ID and SHA-256.
    pub(crate) async fn attach_proof(
        &self,
        caller: &Credentials,
        agent: &mut Agent,
        task_id: &str,
        proof: ProofBytes<'_>,
    ) -> (String, String) {
        let sha = Digest::hash(proof.bytes).to_string();
        let admitted = self.client(caller).admit().await.unwrap();
        let reserve = json!({"task_id": task_id, "kind": "attachment", "name": proof.name,
            "size": proof.bytes.len(), "sha256": sha});
        let reply = self
            .http
            .post(format!("{}/v1/projects/{PROJECT}/uploads", self.origin))
            .bearer_auth(&caller.access_token)
            .header("checklist-command-id", admitted.command_id.to_string())
            .header("checklist-command-admission", admitted.proof())
            .header("content-type", "application/json")
            .body(reserve.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK, "upload reservation");
        let reserved: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
        let upload = reserved["data"]["upload_id"].as_str().unwrap().to_owned();
        self.transfer(&reserved["data"]["transfer"], proof.bytes)
            .await;
        wait_transfer_closed(&self.fixture.pool, Uuid::parse_str(&upload).unwrap()).await;
        let args = json!({"project_id": PROJECT, "task_id": task_id, "staged_upload": upload,
            "name": proof.name, "mode": "managed", "expected_sha256": sha});
        let added = agent.ok("attachment_add", args).await;
        (added["data"]["id"].as_str().unwrap().to_owned(), sha)
    }

    async fn transfer(&self, transfer: &Value, bytes: &[u8]) {
        let mut put = self.http.put(transfer["url"].as_str().unwrap());
        for (name, value) in transfer["headers"].as_object().unwrap() {
            put = put.header(name, value.as_str().unwrap());
        }
        let reply = put.body(bytes.to_vec()).send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK, "transfer edge PUT");
    }
}

/// A Claude container conversation on the approved workspace.
fn binding(conversation: &str) -> BrokerBinding {
    let mut binding = native_binding();
    binding.provider = "claude".into();
    binding.conversation = conversation.into();
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .map(str::to_owned)
        .into();
    binding.capabilities = CAPS.iter().map(|cap| (*cap).to_owned()).collect();
    binding
}

/// Board scaffolding only: the project, its statuses and one Epic. Tickets come from the MCP.
async fn seed_board(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    let storage = "INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')";
    sqlx::query(storage).execute(&fixture.pool).await.unwrap();
    for statement in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='W36',
            next_ticket_number=1, next_triage_number=1 WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1, s.name, 1, s.name, s.name, s.n FROM unnest(
            ARRAY['queued','active','review','blocked','done','canceled']) WITH ORDINALITY s(name,n)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'w36-epic','W36-E1',1,'Daily worker flow')",
    ] {
        let query = sqlx::query(statement).bind(PROJECT);
        query.execute(&fixture.pool).await.unwrap();
    }
}
