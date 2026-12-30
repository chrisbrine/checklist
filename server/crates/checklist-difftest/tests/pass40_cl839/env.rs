//! Isolated live PostgreSQL 19 + HTTPS MCP fixture for CL-839 regression tests.

use crate::{
    suite_pass40_cl839::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding},
    suite_pass40_cl839::pass36_https, suite_pass40_cl839::s3_stub};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) const EPIC_ID: &str = "cl839-epic-1";
pub(crate) const TRIAGE_ID: &str = "cl839-triage-1";
pub(crate) const TASK_KEEP: &str = "cl839-task-keep";
pub(crate) const TASK_OTHER: &str = "cl839-task-other";
pub(crate) const TASK_GEN: &str = "cl839-task-gen";
pub(crate) const TASK_CONV: &str = "cl839-task-conv";
pub(crate) const TASK_ENDED: &str = "cl839-task-ended";
pub(crate) const TASK_TAKEN: &str = "cl839-task-taken";
pub(crate) const TASK_FLOW: &str = "cl839-task-flow";
pub(crate) const TASK_OWNER: &str = "cl839-task-owner";

const CAPS: &[&str] = &[
    "task_get",
    "task_context",
    "task_create",
    "triage_orchestrate",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_takeover",
    "work_resume",
    "work_submit",
    "work_submit_prepare",
    "review_context",
    "review_evidence_add",
    "review_record",
    "review_prepare_assessment",
];

pub(crate) struct Cl839Env {
    pub(crate) fixture: Fixture,
    pub(crate) machine_key: Key,
    pub(crate) machine_creds: Credentials,
    pub(crate) second_key: Key,
    pub(crate) second_machine: Credentials,
    pub(crate) origin: String,
    roots_pem: String,
    _objects: s3_stub::ObjectStack,
    handle: JoinHandle<()>,
}

impl Drop for Cl839Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl839Env {
    pub(crate) async fn try_start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass40_cl839 live PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = Fixture::new().await;
        seed_project(&fixture).await;
        let (machine_key, machine_creds) =
            enroll_claude_machine(&fixture, "cl839-machine-1", "cl839-ws-1", "cl839-root-1").await;
        let (second_key, second_machine) =
            enroll_claude_machine(&fixture, "cl839-machine-2", "cl839-ws-2", "cl839-root-2").await;
        let _ = pass36_https::wait_transfer_closed;
        let (roots_pem, tls) = pass36_https::make_tls().await;
        let objects =
            s3_stub::ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, handle) = pass36_https::spawn_https(&fixture, &objects, tls).await;
        Some(Self {
            fixture,
            machine_key,
            machine_creds,
            second_key,
            second_machine,
            origin,
            roots_pem,
            _objects: objects,
            handle,
        })
    }

    pub(crate) fn claude_binding(&self, ws_id: &str, root_ref: &str, conv: &str) -> BrokerBinding {
        let mut b = native_binding();
        b.provider = "claude".into();
        b.native_installation = "t3code-claude".into();
        b.binding_scope = "claude_container".into();
        b.workspace_id = ws_id.into();
        b.root_ref = root_ref.into();
        b.root_fingerprint = Digest::hash(root_ref.as_bytes());
        b.conversation = conv.into();
        b.roles = ["worker", "orchestrator", "reviewer"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        b.capabilities = CAPS.iter().map(|c| (*c).to_owned()).collect();
        b
    }

    pub(crate) async fn enroll_primary(&self, binding: &BrokerBinding) -> Credentials {
        self.fixture
            .agent(&self.machine_key, &self.machine_creds, binding)
            .await
    }

    pub(crate) async fn enroll_secondary(&self, binding: &BrokerBinding) -> Credentials {
        self.fixture
            .agent(&self.second_key, &self.second_machine, binding)
            .await
    }

    pub(crate) async fn call_raw(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
    ) -> (bool, Value) {
        let trust = checklist_client::transport::Trust::PemRoots(self.roots_pem.as_bytes());
        let client = checklist_client::commands::Server::new(&self.origin, trust).unwrap();
        let session = client.session(&self.origin, &creds.access_token).unwrap();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 839,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        let reply = Mcp::new(session).exchange(req).await;
        assert!(reply.get("error").is_none(), "{tool} rpc error: {reply}");
        let result = &reply["result"];
        let is_err = result["isError"].as_bool().unwrap_or(false);
        (is_err, result["structuredContent"].clone())
    }

    pub(crate) async fn call(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        err: bool,
    ) -> Value {
        let (is_err, body) = self.call_raw(creds, tool, args).await;
        assert_eq!(is_err, err, "{tool} expected isError={err}: {body}");
        body
    }

    pub(crate) async fn ok(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        self.call(creds, tool, args, false).await
    }

    pub(crate) async fn err(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        self.call(creds, tool, args, true).await
    }

    pub(crate) async fn claim_task(
        &self,
        creds: &Credentials,
        task_id: &str,
    ) -> (String, String, i64) {
        let rev = self
            .ok(
                creds,
                "task_get",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await["revision"]
            .as_i64()
            .unwrap();
        let claimed = self
            .ok(
                creds,
                "work_claim",
                json!({"project_id": PROJECT, "task_id": task_id, "expected_revision": rev}),
            )
            .await["data"]
            .clone();
        (
            claimed["id"].as_str().unwrap().to_owned(),
            claimed["claim_token"].as_str().unwrap().to_owned(),
            claimed["task"]["revision"].as_i64().unwrap(),
        )
    }
}

async fn enroll_claude_machine(
    fixture: &Fixture,
    machine_id: &str,
    ws_id: &str,
    root_ref: &str,
) -> (Key, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.providers = ["claude".to_owned()].into_iter().collect();
    let ws = &mut approval.workspaces[0];
    ws.id = ws_id.into();
    ws.root_ref = root_ref.into();
    ws.root_fingerprint = Digest::hash(root_ref.as_bytes());
    ws.binding_scope = "claude_container".into();
    ws.capabilities = CAPS.iter().map(|c| (*c).to_owned()).collect();
    let creds = fixture
        .enroll_machine_target(
            &key,
            key.target(machine_id, KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    (key, creds)
}

async fn seed_project(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='CL839',
         next_ticket_number=20 WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position
         FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'CL839-E1',1,'CL-839 Epic')")
        .bind(PROJECT).bind(EPIC_ID).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'CL839-T1',1,'CL-839 Triage')")
        .bind(PROJECT).bind(TRIAGE_ID).execute(&fixture.pool).await.unwrap();
    seed_tickets(&fixture.pool).await;
}

async fn seed_tickets(pool: &sqlx::PgPool) {
    let ids = [
        TASK_KEEP, TASK_OTHER, TASK_GEN, TASK_CONV, TASK_ENDED, TASK_TAKEN, TASK_FLOW, TASK_OWNER,
    ];
    let keys = [
        "CL839-1", "CL839-2", "CL839-3", "CL839-4", "CL839-5", "CL839-6", "CL839-7", "CL839-8",
    ];
    let titles = [
        "Continuity ticket",
        "Another holder ticket",
        "New generation ticket",
        "Same conversation new session ticket",
        "Ended attempt ticket",
        "Taken over attempt ticket",
        "Cross-tool stale flow ticket",
        "Owner-held stale ticket",
    ];
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
         SELECT $1,t.id,t.key,1,$2,'queued',t.title,'CL-839 test brief',
                CASE WHEN t.id = $6 THEN 'question' ELSE 'work' END,'normal','ready',
                CASE WHEN t.id = $6 THEN '{\"acceptance\":[]}'::jsonb
                     ELSE '{\"acceptance\":[\"Item 1\"]}'::jsonb END
         FROM unnest($3::text[],$4::text[],$5::text[]) AS t(id,key,title)",
    )
    .bind(PROJECT)
    .bind(EPIC_ID)
    .bind(&ids[..])
    .bind(&keys[..])
    .bind(&titles[..])
    .bind(TASK_FLOW)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) fn assert_secrets_absent(reply: &Value, secrets: &[&str]) {
    let serialized = reply.to_string();
    for secret in secrets {
        assert!(!secret.is_empty());
        assert!(!serialized.contains(secret), "secret leaked in {reply}");
    }
}
