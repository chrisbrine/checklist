//! Shared PostgreSQL 19 + live HTTPS MCP fixture for CL-722 integration tests.

use super::server;
use crate::suite_pass39_cl722::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_A: &str = "cl722-epic-a";
pub(crate) const TRIAGE_A: &str = "cl722-triage-a";
pub(crate) const TASK_A1: &str = "cl722-task-a1";
pub(crate) const TASK_A2: &str = "cl722-task-a2";

const FULL_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "task_list",
    "task_get",
    "task_context",
    "task_create",
    "task_edit",
    "task_transition",
    "task_link",
    "epic_list",
    "triage_list",
    "triage_overview",
    "triage_edit",
    "triage_orchestrate",
    "group_membership",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_takeover",
    "work_recover",
    "work_submit",
    "work_resume",
    "work_wait_list",
    "my_work",
    "changes_list",
    "history_list",
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "session_list",
    "human_request_get",
    "human_request_create",
    "policy_get",
    "policy_apply",
    "policy_acknowledge",
    "review_request",
    "review_context",
    "review_record",
    "command_status",
    "operation_get",
    "operation_wait",
];

const NARROW_READ_CAPS: &[&str] = &["my_work", "session_inbox", "triage_list"];

pub(crate) struct Cl722Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) narrow_worker: Credentials,
    machine_key: Key,
    machine_creds: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Cl722Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl722Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_project(&fixture).await;
        let (machine_key, machine_creds, worker_a, worker_b) = enroll_full_workers(&fixture).await;
        let narrow_worker = enroll_narrow_worker(&fixture).await;
        let (origin, roots, handle) = server::start(&fixture).await;
        Self {
            fixture,
            worker_a,
            worker_b,
            narrow_worker,
            machine_key,
            machine_creds,
            origin,
            roots,
            handle,
        }
    }

    pub(crate) async fn reenroll_worker_a(&self) -> Credentials {
        let mut binding = full_binding("cl722-worker-a");
        binding.binding_scope = "codex_container".into();
        self.fixture
            .agent(&self.machine_key, &self.machine_creds, &binding)
            .await
    }

    pub(crate) async fn reenroll_worker_a_changed_grant(&self) -> Credentials {
        let mut binding = full_binding("cl722-worker-a");
        binding.roles.remove("reviewer");
        self.fixture
            .agent(&self.machine_key, &self.machine_creds, &binding)
            .await
    }

    pub(crate) async fn enroll_role_worker(
        &self,
        conversation: &str,
        roles: &[&str],
    ) -> Credentials {
        let mut binding = full_binding(conversation);
        binding.roles = roles.iter().map(|s| (*s).to_owned()).collect();
        self.fixture
            .agent(&self.machine_key, &self.machine_creds, &binding)
            .await
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    async fn rpc(&self, mcp: &mut Mcp, method: &str, params: Value) -> Value {
        let reply = mcp
            .exchange(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert!(reply.get("error").is_none(), "{method} error: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn list_tools(&self, mcp: &mut Mcp) -> Vec<Value> {
        self.rpc(mcp, "tools/list", json!({})).await["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let result = self
            .rpc(mcp, "tools/call", json!({"name": name, "arguments": args}))
            .await;
        assert_ne!(result["isError"], true, "{name} failed: {result}");
        result["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let result = self
            .rpc(mcp, "tools/call", json!({"name": name, "arguments": args}))
            .await;
        assert_eq!(result["isError"], true, "{name} expected error: {result}");
        result["structuredContent"].clone()
    }

    pub(crate) async fn command_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(crate) async fn delivery_acked(&self, delivery_id: &str) -> bool {
        let acked: Option<String> = sqlx::query_scalar(
            "SELECT acknowledged_at::text FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(delivery_id)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        acked.is_some()
    }

    pub(crate) async fn insert_owner_direction(
        &self,
        task_id: &str,
        recipient: &str,
        body: &str,
    ) -> (String, String) {
        let proof_id = Uuid::new_v4();
        let msg_id = Uuid::new_v4().to_string();
        let del_id = Uuid::new_v4().to_string();
        let pool = &self.fixture.pool;
        let inc = self.fixture.store.identity().incarnation;
        sqlx::query(
            "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
             VALUES($1,'owner-device',1,'fixture-owner',$2,'message_send',$3,$4,$5,$6,$7,'{}'::jsonb,clock_timestamp())",
        )
        .bind(proof_id).bind(Uuid::new_v4()).bind(PROJECT).bind(inc)
        .bind(vec![11u8; 32]).bind(vec![12u8; 32]).bind(vec![13u8; 64])
        .execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,
              effective_audience,body,requires_action,created_at)
             VALUES($1,$2,1,$3,'fixture-owner','owner','owner_verified',$4,'direction','all',$5,true,clock_timestamp())",
        )
        .bind(PROJECT).bind(&msg_id).bind(task_id).bind(proof_id).bind(body)
        .execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_role,state,external_outcome,created_at)
             VALUES($1,$2,1,$3,$4,1,'handler','queued','never_dispatched',clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&del_id)
        .bind(&msg_id)
        .bind(recipient)
        .execute(pool)
        .await
        .unwrap();
        (msg_id, del_id)
    }

    pub(crate) async fn seed_returned_review(&self, session_id: &str) -> String {
        let task_id = "cl722-returned-task".to_owned();
        let db = &self.fixture.pool;
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,'CL722-9',2,$3,'queued','Returned Rework','Address review finding','work','high','ready')",
        )
        .bind(PROJECT)
        .bind(&task_id)
        .bind(EPIC_A)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts
             (project_id,id,revision,task_id,session_id,principal,phase,state,started_at)
             VALUES($1,'cl722-ret-att',1,$2,$3,$3,'implementation','submitted',clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&task_id)
        .bind(session_id)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.findings
             (project_id,id,revision,task_id,gate,severity,state,details,created_at)
             VALUES($1,'cl722-ret-finding',1,$2,'review','blocking','open',jsonb_build_object('summary','Missing validation check'),clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&task_id)
        .execute(db)
        .await
        .unwrap();
        task_id
    }
}

async fn seed_project(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='CL722', next_ticket_number=20 WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
    ] {
        sqlx::query(sql).bind(PROJECT).execute(&fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'CL722-E1',1,'CL-722 Epic')")
        .bind(PROJECT).bind(EPIC_A).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'CL722-T1',1,'CL-722 Triage')")
        .bind(PROJECT).bind(TRIAGE_A).execute(&fixture.pool).await.unwrap();
    for (id, key, title) in [
        (TASK_A1, "CL722-1", "Primary Task"),
        (TASK_A2, "CL722-2", "Secondary Task"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Concrete brief','work','normal','ready')",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(EPIC_A)
        .bind(title)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

fn full_binding(conversation: &str) -> checklist_domain::identity::BrokerBinding {
    let mut binding = native_binding();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    binding.capabilities = FULL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = conversation.into();
    binding
}

async fn enroll_full_workers(fixture: &Fixture) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = FULL_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl722-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let worker_a = fixture
        .agent(&key, &machine, &full_binding("cl722-worker-a"))
        .await;
    let worker_b = fixture
        .agent(&key, &machine, &full_binding("cl722-worker-b"))
        .await;
    (key, machine, worker_a, worker_b)
}

async fn enroll_narrow_worker(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Read);
    approval.workspaces[0].id = "cl722-narrow-ws".into();
    approval.workspaces[0].root_ref = "cl722-narrow-root".into();
    approval.workspaces[0].root_fingerprint = Digest::hash(b"cl722 narrow root");
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities =
        NARROW_READ_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl722-narrow-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.workspace_id = "cl722-narrow-ws".into();
    binding.root_ref = "cl722-narrow-root".into();
    binding.root_fingerprint = Digest::hash(b"cl722 narrow root");
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker"].into_iter().map(str::to_owned).collect();
    binding.capabilities = NARROW_READ_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = "cl722-narrow-worker".into();
    fixture.agent(&key, &machine, &binding).await
}
