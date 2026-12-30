//! Isolated PostgreSQL 19 + loopback HTTPS MCP harness for CL-821 tests.

use crate::suite_pass40_cl821::identity_fixture::{Fixture, Key, PROJECT, approve_bound_workspace, native_binding};
use crate::suite_pass40_cl821::server;
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_ID: &str = "cl821-epic";
pub(crate) const TRIAGE_ID: &str = "cl821-triage";
pub(crate) const SEED_TASK_ID: &str = "cl821-task";

pub(crate) const ORCH_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "task_list",
    "task_get",
    "task_context",
    "task_create",
    "triage_list",
    "triage_overview",
    "triage_orchestrate",
    "group_membership",
    "work_resume",
    "my_work",
    "session_inbox",
    "session_list",
    "command_status",
];

pub(crate) const READONLY_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "triage_list",
    "triage_overview",
    "work_resume",
    "my_work",
    "session_inbox",
];

pub(crate) struct Cl821Env {
    pub(crate) fixture: Fixture,
    origin: String,
    roots_pem: String,
    handle: JoinHandle<()>,
}

impl Drop for Cl821Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl821Env {
    pub(crate) async fn start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass40_cl821 live PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = Fixture::new().await;
        seed_project(&fixture).await;
        let (origin, roots_pem, handle) = server::start(&fixture).await;
        Some(Self {
            fixture,
            origin,
            roots_pem,
            handle,
        })
    }

    pub(crate) async fn enroll_machine(
        &self,
        label: &str,
        provider: &str,
        scope: &str,
        installation: &str,
        conversation: &str,
    ) -> (Key, Credentials, BrokerBinding) {
        let binding = BrokerBinding {
            provider: provider.into(),
            native_installation: installation.into(),
            binding_scope: scope.into(),
            conversation: conversation.into(),
            workspace_id: format!("cl821-{label}-ws"),
            root_ref: format!("cl821-{label}-root"),
            root_fingerprint: Digest::hash(format!("cl821 {label} root").as_bytes()),
            roles: ["worker", "reviewer", "orchestrator"]
                .map(str::to_owned)
                .into(),
            capabilities: ORCH_CAPS.iter().map(|s| (*s).to_owned()).collect(),
            ..native_binding()
        };
        let approval = approve_bound_workspace(&binding, Permission::Write);
        let key = Key::new();
        let target = key.target(
            &format!("cl821-{label}-machine"),
            KeyPurpose::MachineAttestation,
        );
        let machine = self
            .fixture
            .enroll_machine_target(&key, target, approval)
            .await;
        (key, machine, binding)
    }

    pub(crate) fn mcp(&self, creds: &Credentials) -> Mcp {
        let trust = Trust::PemRoots(self.roots_pem.as_bytes());
        let srv = Server::new(&self.origin, trust).unwrap();
        let session = srv.session(&self.origin, &creds.access_token).unwrap();
        Mcp::new(session)
    }

    async fn invoke(&self, mcp: &mut Mcp, tool: &str, args: Value, expect_error: bool) -> Value {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": Uuid::new_v4().to_string(),
            "method": "tools/call",
            "params": {"name": tool, "arguments": args},
        });
        let envelope = mcp.exchange(payload).await;
        assert!(envelope.get("error").is_none(), "{tool} rpc: {envelope}");
        let result = &envelope["result"];
        let is_err = result["isError"] == true;
        assert_eq!(is_err, expect_error, "{tool} isError={is_err}: {result}");
        result["structuredContent"].clone()
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        self.invoke(mcp, name, args, false).await
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        self.invoke(mcp, name, args, true).await
    }

    pub(crate) async fn triage_revision(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(TRIAGE_ID)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    pub(crate) async fn start_triage(&self, mcp: &mut Mcp) -> Value {
        self.ok(
            mcp,
            "triage_orchestrate",
            json!({
                "project_id": PROJECT,
                "triage_id": TRIAGE_ID,
                "action": "start",
                "expected_revision": 1,
            }),
        )
        .await
    }
}

async fn seed_project(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('cl821-storage')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='CL821', next_ticket_number=10 WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
    ] {
        sqlx::query(sql)
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,$2,'CL821-E1',1,'CL821 Epic')",
    )
    .bind(PROJECT)
    .bind(EPIC_ID)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,$2,'CL821-T1',1,'CL821 Active Triage')",
    )
    .bind(PROJECT)
    .bind(TRIAGE_ID)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         VALUES($1,$2,'CL821-1',1,$3,'queued','Seeded ticket','CL-821 fixture','work','normal','ready')",
    )
    .bind(PROJECT)
    .bind(SEED_TASK_ID)
    .bind(EPIC_ID)
    .execute(&fixture.pool)
    .await
    .unwrap();
}
