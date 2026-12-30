//! Shared PostgreSQL 19 + MCP fixture for Pass 32 messaging tests.

use super::server;
use crate::suite_pass32::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, add_other_project_workspace, machine_approval,
    native_binding,
};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) const EPIC_A: &str = "p32-epic-a";
pub(crate) const EPIC_B: &str = "p32-epic-b";
pub(crate) const TRIAGE_A: &str = "p32-triage-a";
pub(crate) const TRIAGE_B: &str = "p32-triage-b";
pub(crate) const TASK_A1: &str = "p32-task-a1";
pub(crate) const TASK_A2: &str = "p32-task-a2";
pub(crate) const TASK_B1: &str = "p32-task-b1";

const MSG_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "task_list",
    "task_get",
    "task_context",
    "task_create",
    "triage_list",
    "triage_orchestrate",
    "group_membership",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_delegate",
    "work_child_accept",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_handoff",
    "my_work",
    "history_list",
    "message_send",
    "message_mentions_prepare",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "session_list",
    "command_status",
];

pub(crate) struct Pass32Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) claude_worker: Credentials,
    pub(crate) claude_machine: Credentials,
    pub(crate) codex_key: Key,
    pub(crate) codex_machine: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Pass32Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Pass32Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_dual_projects(&fixture).await;
        let (codex_key, codex_machine, worker_a, worker_b) = enroll_codex_workers(&fixture).await;
        let (claude_machine, claude_worker) = enroll_claude_worker(&fixture).await;
        let (origin, roots, handle) = server::start(&fixture).await;
        Self {
            fixture,
            worker_a,
            worker_b,
            claude_worker,
            claude_machine,
            codex_key,
            codex_machine,
            origin,
            roots,
            handle,
        }
    }

    pub(crate) fn mcps(&self) -> (Mcp, Mcp, Mcp) {
        (
            self.mcp(&self.worker_a),
            self.mcp(&self.worker_b),
            self.mcp(&self.claude_worker),
        )
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    pub(crate) async fn raw_call(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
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
        let res = self.raw_call(mcp, name, args).await;
        assert_ne!(res["isError"], true, "{name} failed: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let res = self.raw_call(mcp, name, args).await;
        assert_eq!(res["isError"], true, "{name} expected error: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn reenroll_worker_a(&self) -> Credentials {
        let binding = codex_worker_binding("p32-worker-a");
        self.fixture
            .agent(&self.codex_key, &self.codex_machine, &binding)
            .await
    }

    pub(crate) async fn claim_ticket(
        &self,
        mcp: &mut Mcp,
        project: &str,
        task_id: &str,
    ) -> (String, String) {
        let task = self
            .ok(
                mcp,
                "task_get",
                json!({"project_id": project, "task_id": task_id}),
            )
            .await;
        let expected_revision = task["revision"].as_i64().unwrap();
        let reply = self
            .ok(
                mcp,
                "work_claim",
                json!({
                    "project_id": project,
                    "task_id": task_id,
                    "phase": "implementation",
                    "expected_revision": expected_revision,
                    "policy_revision": 1,
                    "file_scopes": [],
                    "lane_scopes": [],
                }),
            )
            .await;
        (
            reply["data"]["id"].as_str().unwrap().to_owned(),
            reply["data"]["claim_token"].as_str().unwrap().to_owned(),
        )
    }
}

async fn seed_dual_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for spec in [
        (PROJECT, EPIC_A, TRIAGE_A, TASK_A1, "Alpha Shared Ticket"),
        (
            OTHER_PROJECT,
            EPIC_B,
            TRIAGE_B,
            TASK_B1,
            "Beta Shared Ticket",
        ),
    ] {
        seed_one_project(fixture, spec).await;
    }
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         VALUES($1,$2,'SHARED-2',1,$3,'queued','Alpha Second Ticket','Related ticket brief','work','normal','ready')",
    )
    .bind(PROJECT)
    .bind(TASK_A2)
    .bind(EPIC_A)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn seed_one_project(
    fixture: &Fixture,
    (project, epic, triage, task, title): (&str, &str, &str, &str, &str),
) {
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='SHARED', next_ticket_number=10 WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position
         FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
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
         VALUES($1,$2,'SHARED-1',1,$3,'queued',$4,'Seeded Pass 32 brief','work','normal','ready')",
    )
    .bind(project)
    .bind(task)
    .bind(epic)
    .bind(title)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn enroll_codex_workers(fixture: &Fixture) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = MSG_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("p32-codex-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = codex_worker_binding("p32-worker-a");
    let worker_a = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "p32-worker-b".into();
    let worker_b = fixture.agent(&key, &machine, &binding).await;
    (key, machine, worker_a, worker_b)
}

fn worker_binding(
    provider: &str,
    scope: &str,
    conversation: &str,
) -> checklist_domain::identity::BrokerBinding {
    let mut binding = native_binding();
    binding.provider = provider.into();
    binding.binding_scope = scope.into();
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    binding.capabilities = MSG_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = conversation.into();
    binding
}

fn codex_worker_binding(conversation: &str) -> checklist_domain::identity::BrokerBinding {
    worker_binding("codex", "codex_container", conversation)
}

async fn enroll_claude_worker(fixture: &Fixture) -> (Credentials, Credentials) {
    let key = Key::new();
    let mut binding = worker_binding(
        "claude",
        "claude_container",
        "00000000-0000-4000-8000-00000000c1a0",
    );
    binding.workspace_id = "claude-workspace".into();
    binding.root_ref = "claude-root".into();
    binding.root_fingerprint = checklist_domain::identity::Digest::hash(b"claude fixture root");

    let mut approval = machine_approval(Permission::Write);
    approval.providers = ["claude".to_owned()].into();
    approval.all_projects = true;
    approval.workspaces[0].id = binding.workspace_id.clone();
    approval.workspaces[0].root_ref = binding.root_ref.clone();
    approval.workspaces[0].root_fingerprint = binding.root_fingerprint;
    approval.workspaces[0].binding_scope = "claude_container".into();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    add_other_project_workspace(&mut approval);
    approval.workspaces[1].id = "claude-other-workspace".into();
    approval.workspaces[1].binding_scope = "claude_container".into();
    approval.workspaces[1].capabilities = binding.capabilities.clone();

    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("p32-claude-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let worker = fixture.agent(&key, &machine, &binding).await;
    (machine, worker)
}
