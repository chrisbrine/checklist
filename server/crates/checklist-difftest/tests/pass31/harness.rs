//! Shared HTTPS + PostgreSQL 19 MCP harness for Pass 31 tests.

use super::server::spawn_server;
use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, add_other_project_workspace, machine_approval,
    native_binding,
};
use axum::http::{StatusCode, header};
use checklist_client::{
    commands::{
        Server,
        mcp::{Mcp, PROTOCOL},
    },
    transport::Trust,
};
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::task::JoinHandle;

pub(crate) const EPIC_A: &str = "p31-epic-a";
pub(crate) const EPIC_B: &str = "p31-epic-b";
pub(crate) const TRIAGE_A: &str = "p31-triage-a";
pub(crate) const TRIAGE_B: &str = "p31-triage-b";
pub(crate) const SEED_TASK_A: &str = "p31-task-a";
pub(crate) const SEED_TASK_B: &str = "p31-task-b";

pub(crate) const ALL_CAPS: &[&str] = &[
    "service_info", "project_list", "project_resolve", "task_list", "task_get", "task_context",
    "task_create", "task_edit", "task_transition", "task_link", "epic_list", "epic_create",
    "epic_edit", "triage_list", "triage_overview", "triage_create", "triage_edit", "triage_orchestrate",
    "group_membership", "work_claim", "work_checkpoint", "work_release", "work_takeover",
    "work_recover", "work_submit", "work_resume", "my_work", "changes_list", "history_list",
    "message_send", "message_ack", "session_inbox", "session_list", "human_request_create",
    "policy_get", "policy_apply", "policy_acknowledge", "review_request", "review_context",
    "review_record", "command_status", "operation_get", "operation_wait",
];

#[derive(Default)]
pub(crate) struct Faults {
    pub(super) drop_replies: AtomicUsize,
}

pub(crate) struct Pass31Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) single_project_worker: Credentials,
    pub(crate) origin: String,
    pub(crate) roots: String,
    pub(crate) http: Client,
    pub(crate) faults: Arc<Faults>,
    machine_key: Key,
    machine_creds: Credentials,
    server: JoinHandle<()>,
}

impl Drop for Pass31Env {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Pass31Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_projects(&fixture).await;
        let (worker_a, worker_b, single_project_worker, machine_key, machine_creds) =
            enroll_workers(&fixture).await;
        let faults = Arc::new(Faults::default());
        let (origin, roots, server) = spawn_server(&fixture, faults.clone()).await;
        let cert = reqwest::Certificate::from_pem(roots.as_bytes()).unwrap();
        let http = Client::builder()
            .no_proxy()
            .add_root_certificate(cert)
            .build()
            .unwrap();
        Self {
            fixture,
            worker_a,
            worker_b,
            single_project_worker,
            origin,
            roots,
            http,
            faults,
            machine_key,
            machine_creds,
            server,
        }
    }

    pub(crate) async fn reenroll_worker_a(&self) -> Credentials {
        let mut binding = native_binding();
        binding.binding_scope = "codex_container".into();
        binding.roles = ["worker", "reviewer", "orchestrator"].into_iter().map(str::to_owned).collect();
        binding.capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned()).collect();
        binding.conversation = "pass31-worker-a".into();
        self.fixture.agent(&self.machine_key, &self.machine_creds, &binding).await
    }

    /// Restart the HTTP/MCP server against the exact same durable PostgreSQL store (CL-563).
    pub(crate) async fn restart_server(&mut self) {
        self.server.abort();
        let (origin, roots, server) = spawn_server(&self.fixture, self.faults.clone()).await;
        let cert = reqwest::Certificate::from_pem(roots.as_bytes()).unwrap();
        self.http = Client::builder()
            .no_proxy()
            .add_root_certificate(cert)
            .build()
            .unwrap();
        self.origin = origin;
        self.roots = roots;
        self.server = server;
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    pub(crate) async fn call(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let req = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        let reply = mcp.exchange(req).await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert!(reply.get("error").is_none(), "protocol error: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let res = self.call(mcp, name, args).await;
        assert_ne!(res["isError"], true, "{name} failed: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let res = self.call(mcp, name, args).await;
        assert_eq!(res["isError"], true, "{name} expected error: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn direct_call(
        &self,
        caller: &Credentials,
        name: &str,
        args: Value,
        meta: Value,
    ) -> Result<Value, reqwest::Error> {
        let mut params = json!({"name": name, "arguments": args});
        for (k, v) in meta.as_object().into_iter().flatten() {
            params["_meta"][k] = v.clone();
        }
        params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        params["_meta"]["io.modelcontextprotocol/clientInfo"] =
            json!({"name": "pass31-test", "version": "1"});
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let resp = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&caller.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", name)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(body.to_string())
            .send()
            .await?;
        let text = resp.text().await?;
        let reply: Value = serde_json::from_str(&text).unwrap();
        Ok(reply["result"].clone())
    }

    pub(crate) async fn mint_admission(&self, caller: &Credentials) -> (String, String) {
        let resp = self
            .http
            .post(format!("{}/v1/command-admissions", self.origin))
            .bearer_auth(&caller.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
        (
            body["command_id"].as_str().unwrap().to_owned(),
            body["command_admission"].as_str().unwrap().to_owned(),
        )
    }

    pub(crate) fn drop_next_reply(&self) {
        self.faults.drop_replies.store(1, Ordering::SeqCst);
    }

    async fn insert_owner_proof(&self, project: &str, action: &str, seed: u8) -> uuid::Uuid {
        let proof_id = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
             VALUES($1,'owner-device',1,'fixture-owner',$2,$3,$4,$5,$6,$7,$8,'{}'::jsonb,clock_timestamp())",
        )
        .bind(proof_id)
        .bind(uuid::Uuid::new_v4())
        .bind(action)
        .bind(project)
        .bind(self.fixture.store.identity().incarnation)
        .bind(vec![seed; 32])
        .bind(vec![seed + 1; 32])
        .bind(vec![seed + 2; 64])
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        proof_id
    }

    pub(crate) async fn insert_owner_direction(
        &self,
        project: &str,
        task_id: &str,
        recipient_session: &str,
        recipient_gen: i64,
        body: &str,
    ) -> (String, String) {
        let proof_id = self.insert_owner_proof(project, "message_send", 1).await;
        let msg_id = uuid::Uuid::new_v4().to_string();
        let del_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,
              effective_audience,body,requires_action,created_at)
             VALUES($1,$2,1,$3,'fixture-owner','owner','owner_verified',$4,'direction','all',$5,true,clock_timestamp())",
        )
        .bind(project)
        .bind(&msg_id)
        .bind(task_id)
        .bind(proof_id)
        .bind(body)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_role,state,external_outcome,created_at)
             VALUES($1,$2,1,$3,$4,$5,'holder','queued','never_dispatched',clock_timestamp())",
        )
        .bind(project)
        .bind(&del_id)
        .bind(&msg_id)
        .bind(recipient_session)
        .bind(recipient_gen)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        (msg_id, del_id)
    }

    pub(crate) async fn answer_human_request(
        &self,
        project: &str,
        request_id: &str,
        payload: Value,
    ) -> String {
        let proof_id = self.insert_owner_proof(project, "human_request_answer", 4).await;
        let resp_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.request_responses
             (project_id,id,request_id,revision,form_revision,origin,proof_id,created_at,payload)
             VALUES($1,$2,$3,1,1,'owner_verified',$4,clock_timestamp(),$5)",
        )
        .bind(project)
        .bind(&resp_id)
        .bind(request_id)
        .bind(proof_id)
        .bind(payload)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE checklist.human_requests SET state='answered', revision=revision+1, updated_at=clock_timestamp()
             WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(request_id)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        resp_id
    }
}

async fn seed_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for (project, epic, triage, task, title) in [
        (PROJECT, EPIC_A, TRIAGE_A, SEED_TASK_A, "Project A Seed Task"),
        (OTHER_PROJECT, EPIC_B, TRIAGE_B, SEED_TASK_B, "Project B Seed Task"),
    ] {
        for sql in [
            "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
            "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='SHARED', next_ticket_number=10 WHERE id=$1",
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
        ] {
            sqlx::query(sql).bind(project).execute(&fixture.pool).await.unwrap();
        }
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'SHARED-E1',1,'Shared Epic')")
            .bind(project).bind(epic).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'SHARED-T1',1,'Shared Triage')")
            .bind(project).bind(triage).execute(&fixture.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,'SHARED-1',1,$3,'queued',$4,'Seeded brief','work','normal','ready')",
        )
        .bind(project)
        .bind(task)
        .bind(epic)
        .bind(title)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

async fn enroll_workers(fixture: &Fixture) -> (Credentials, Credentials, Credentials, Key, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("pass31-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker", "reviewer", "orchestrator"].into_iter().map(str::to_owned).collect();
    binding.capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = "pass31-worker-a".into();
    let worker_a = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "pass31-worker-b".into();
    let worker_b = fixture.agent(&key, &machine, &binding).await;

    let single_key = Key::new();
    let mut single_approval = machine_approval(Permission::Write);
    single_approval.workspaces[0].id = "single-workspace".into();
    single_approval.workspaces[0].root_ref = "single-root".into();
    single_approval.workspaces[0].root_fingerprint =
        checklist_domain::identity::Digest::hash(b"single fixture root");
    single_approval.workspaces[0].capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let single_machine = fixture
        .enroll_machine_target(
            &single_key,
            single_key.target("pass31-single-machine", KeyPurpose::MachineAttestation),
            single_approval,
        )
        .await;
    let mut single_binding = native_binding();
    single_binding.workspace_id = "single-workspace".into();
    single_binding.root_ref = "single-root".into();
    single_binding.root_fingerprint =
        checklist_domain::identity::Digest::hash(b"single fixture root");
    single_binding.roles = ["worker", "reviewer", "orchestrator"].into_iter().map(str::to_owned).collect();
    single_binding.capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    single_binding.conversation = "pass31-single-worker".into();
    let single_worker = fixture.agent(&single_key, &single_machine, &single_binding).await;
    (worker_a, worker_b, single_worker, key, machine)
}
