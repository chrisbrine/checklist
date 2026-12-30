//! Disposable PostgreSQL 19 store with one session per enrolled host class (CL-664).

use super::net::Net;
use crate::suite_pass36_host_delivery::fixtures::{Fixture, Key, PROJECT, approve_bound_workspace, native_binding};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const TASK_ACTIVE: &str = "h36-task-active";
pub(crate) const TASK_PICKUP: &str = "h36-task-pickup";
pub(crate) const TASK_LATE: &str = "h36-task-late";
pub(crate) const TASK_CHANGE: &str = "h36-task-change";
pub(crate) const TRIAGE: &str = "h36-triage";
const EPIC: &str = "h36-epic";

const TICKETS: &[(&str, &str, &str)] = &[
    (TASK_ACTIVE, "HD-1", "Active recipient ticket"),
    (TASK_PICKUP, "HD-2", "Pickup-only recipient ticket"),
    (TASK_LATE, "HD-3", "Late acknowledgment ticket"),
    (TASK_CHANGE, "HD-4", "Changed recipient ticket"),
];

const CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "task_get",
    "task_context",
    "triage_orchestrate",
    "group_membership",
    "work_claim",
    "work_handoff_offer",
    "work_handoff_accept",
    "my_work",
    "changes_list",
    "history_list",
    "message_send",
    "message_mentions_prepare",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "session_attach_task",
    "session_list",
    "command_status",
];

/// The machine host credential and attestation key shared by its conversations.
struct Host {
    key: Key,
    machine: Credentials,
}

/// One enrolled conversation and the host machine that attested it.
pub(crate) struct Agent {
    pub(crate) session: Credentials,
    host: Arc<Host>,
    binding: BrokerBinding,
}

impl Agent {
    pub(crate) fn machine(&self) -> &Credentials {
        &self.host.machine
    }

    pub(crate) fn id(&self) -> &str {
        &self.session.issuer_id
    }

    pub(crate) fn generation(&self) -> i64 {
        self.session.issuer_generation.parse().unwrap()
    }
}

/// The host classes observed on Nalgrove (T3 containers) and adama (macOS desktop).
pub(crate) struct Env {
    pub(crate) fixture: Fixture,
    pub(crate) net: Net,
    /// `t3code-claude` container conversation: T3 wake eligible.
    pub(crate) claude: Agent,
    /// `t3code-gemini` (Antigravity) container conversation: T3 wake eligible.
    pub(crate) gemini: Agent,
    /// `t3code-codex` container conversation: MCP pickup only, T3 wake refused by design.
    pub(crate) codex: Agent,
    /// Sending orchestrator on the Codex container host.
    pub(crate) sender: Agent,
    /// macOS desktop conversation (Claude Desktop class) on its own machine host.
    pub(crate) mac: Agent,
}

impl Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed(&fixture).await;
        let claude = enroll(&fixture, "h36-t3code-claude", "claude", "container", 1).await;
        let gemini = enroll(&fixture, "h36-t3code-gemini", "gemini", "container", 1).await;
        let mut codex = enroll(&fixture, "h36-t3code-codex", "codex", "container", 2).await;
        let mac = enroll(&fixture, "h36-adama", "claude", "desktop", 1).await;
        let net = Net::start(&fixture).await;
        let sender = codex.pop().unwrap();
        Self {
            fixture,
            net,
            claude: one(claude),
            gemini: one(gemini),
            codex: one(codex),
            sender,
            mac: one(mac),
        }
    }

    pub(crate) async fn ok(&self, who: &Agent, tool: &str, args: Value) -> Value {
        self.net.ok(&who.session, tool, args).await
    }

    pub(crate) async fn err_code(&self, who: &Agent, tool: &str, args: Value) -> String {
        let reply = self.net.err(&who.session, tool, args).await;
        reply["error"]["code"].as_str().unwrap().to_owned()
    }

    /// Claim `task` as `who` and return `(attempt_id, claim_token)`.
    pub(crate) async fn claim(&self, who: &Agent, task: &str) -> (String, String) {
        let ticket = self
            .ok(
                who,
                "task_get",
                json!({"project_id":PROJECT,"task_id":task}),
            )
            .await;
        let args = json!({"project_id":PROJECT,"task_id":task,"phase":"implementation",
            "expected_revision":ticket["revision"],"policy_revision":1,"file_scopes":[],"lane_scopes":[]});
        let claim = self.ok(who, "work_claim", args).await;
        let data = &claim["data"];
        (string(&data["id"]), string(&data["claim_token"]))
    }

    /// Start the shared Triage as `who` and add `task` to it, so `who` is its orchestrator.
    pub(crate) async fn orchestrate(&self, who: &Agent, task: &str) {
        let start =
            json!({"project_id":PROJECT,"triage_id":TRIAGE,"action":"start","expected_revision":1});
        self.ok(who, "triage_orchestrate", start).await;
        let add = json!({"project_id":PROJECT,"kind":"triage","group_id":TRIAGE,"action":"add",
            "task_id":task,"expected_revision":2});
        self.ok(who, "group_membership", add).await;
    }

    /// Re-attest the same conversation, which raises its authorization generation.
    pub(crate) async fn reenroll(&self, agent: &Agent) -> Credentials {
        let host = &agent.host;
        self.fixture
            .agent(&host.key, &host.machine, &agent.binding)
            .await
    }

    /// Mark one session offline the way a disconnected host leaves it (disposable store only).
    pub(crate) async fn disconnect(&self, agent: &Agent) {
        sqlx::query("UPDATE checklist.sessions SET state='disconnected' WHERE id=$1")
            .bind(agent.id())
            .execute(&self.fixture.pool)
            .await
            .unwrap();
    }

    /// Count stored messages and deliveries, the ground truth for duplicate-send checks.
    pub(crate) async fn counts(&self) -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM checklist.messages WHERE project_id=$1),
                    (SELECT count(*) FROM checklist.deliveries WHERE project_id=$1)",
        )
        .bind(PROJECT)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    /// Stored delivery outcome and details JSON (ground truth for ticketless deliveries).
    pub(crate) async fn delivery_record(&self, delivery_id: &str) -> (String, Value) {
        sqlx::query_as(
            "SELECT external_outcome, details FROM checklist.deliveries
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(delivery_id)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }
}

pub(crate) fn string(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected string: {value}"))
        .to_owned()
}

fn one(mut agents: Vec<Agent>) -> Agent {
    agents.pop().unwrap()
}

async fn enroll(f: &Fixture, host: &str, provider: &str, class: &str, count: usize) -> Vec<Agent> {
    let key = Key::new();
    let mut binding = native_binding();
    binding.provider = provider.into();
    binding.binding_scope = format!("{provider}_{class}");
    binding.workspace_id = format!("{host}-workspace");
    binding.root_ref = format!("{host}-root");
    binding.root_fingerprint = Digest::hash(host.as_bytes());
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .map(str::to_owned)
        .into();
    binding.capabilities = CAPS.iter().map(|cap| (*cap).to_owned()).collect();
    let mut approval = approve_bound_workspace(&binding, Permission::Write);
    approval.all_projects = class == "container";
    let target = key.target(host, KeyPurpose::MachineAttestation);
    let machine = f.enroll_machine_target(&key, target, approval).await;
    let host = Arc::new(Host { key, machine });
    let mut agents = Vec::with_capacity(count);
    for _ in 0..count {
        binding.conversation = Uuid::new_v4().to_string();
        let session = f.agent(&host.key, &host.machine, &binding).await;
        agents.push(Agent {
            session,
            host: host.clone(),
            binding: binding.clone(),
        });
    }
    agents
}

async fn seed(f: &Fixture) {
    f.store.prepare_event_window().await.unwrap();
    let setup = [
        "INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')",
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        // Mirror the production CL policy, which allows Codex, Claude and Gemini workers.
        "UPDATE checklist.projects SET agent_rule_changes='allowed',key_prefix='HD',next_ticket_number=20,
         details=details || jsonb_build_object('policy', COALESCE(details->'policy','{}')
             || '{\"allowed_providers\":[\"codex\",\"claude\",\"gemini\"]}') WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,s,1,s,s,n FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY u(s,n)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'h36-epic','HD-E1',1,'Host delivery')",
        "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'h36-triage','HD-T1',1,'Host delivery round')",
    ];
    for sql in setup {
        let query = sqlx::query(sql);
        let query = if sql.contains("$1") {
            query.bind(PROJECT)
        } else {
            query
        };
        query.execute(&f.pool).await.unwrap();
    }
    for (id, key, title) in TICKETS {
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,$3,1,$4,'queued',$5,'CL-664 host delivery fixture','work','normal','ready')",
        )
        .bind(PROJECT).bind(id).bind(key).bind(EPIC).bind(title)
        .execute(&f.pool).await.unwrap();
    }
}
