//! Minimal PostgreSQL 19 + HTTPS MCP environment for CL-725 integration tests.

use super::server;
use crate::suite_pass39_cl725::identity_fixture::{
    Fixture, Key, add_other_project_workspace, machine_approval, native_binding,
};
pub(crate) use crate::suite_pass39_cl725::identity_fixture::{OTHER_PROJECT, PROJECT};
pub(crate) use checklist_client::commands::mcp::Mcp;
use checklist_client::{commands::Server, transport::Trust};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) const EPIC_CAPTURE: &str = "cl725-epic-capture";
pub(crate) const EPIC_STORAGE: &str = "cl725-epic-storage";
pub(crate) const EPIC_BETA: &str = "cl725-epic-beta";

const TEST_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_settings_get",
    "task_list",
    "task_get",
    "task_context",
    "task_find_related",
    "relation_list",
    "human_request_get",
];

pub(crate) struct Cl725Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) alpha_only: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Cl725Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl725Env {
    pub(crate) async fn start() -> (Self, Mcp, Mcp) {
        let fixture = Fixture::new().await;
        seed_base_projects(&fixture).await;
        let (worker_a, worker_b) = enroll_pair(&fixture).await;
        let alpha_only = enroll_alpha_only(&fixture).await;
        let (origin, roots, handle) = server::start(&fixture).await;
        let env = Self {
            fixture,
            worker_a,
            worker_b,
            alpha_only,
            origin,
            roots,
            handle,
        };
        let mcp_a = env.mcp(&env.worker_a);
        let mcp_b = env.mcp(&env.worker_b);
        (env, mcp_a, mcp_b)
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        Mcp::new(srv.session(&self.origin, &caller.access_token).unwrap())
    }

    pub(crate) async fn call_ok(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        self.invoke(mcp, tool, args, false).await
    }

    pub(crate) async fn call_err(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        self.invoke(mcp, tool, args, true).await
    }

    async fn invoke(&self, mcp: &mut Mcp, tool: &str, args: Value, expect_err: bool) -> Value {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 725,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        let mut reply = mcp.exchange(payload).await;
        let valid_envelope = reply["jsonrpc"] == "2.0" && reply.get("error").is_none();
        assert!(
            valid_envelope,
            "unexpected MCP envelope for {tool}: {reply}"
        );
        let mut result = reply["result"].take();
        let got_err = result["isError"].as_bool().unwrap_or(false);
        assert_eq!(got_err, expect_err, "{tool} isError mismatch: {result}");
        result["structuredContent"].take()
    }

    pub(crate) async fn insert_ticket(&self, spec: TicketSpec<'_>) {
        let details = json!({
            "acceptance": spec.acceptance,
            "acceptance_revision": 1,
            "disposition": spec.disposition,
            "duplicate_of_task_id": spec.duplicate_of,
            "tag_ids": spec.tags,
        });
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,archived,trashed,purged,details,updated_at)
             VALUES($1,$2,$3,1,$4,$5,$6,$7,'work','high','ready',$8,$9,$10,$11,statement_timestamp())",
        )
        .bind(spec.project)
        .bind(spec.id)
        .bind(spec.key)
        .bind(spec.epic)
        .bind(spec.status)
        .bind(spec.title)
        .bind(spec.brief)
        .bind(spec.archived)
        .bind(spec.trashed)
        .bind(spec.purged)
        .bind(details)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    pub(crate) async fn insert_relation(
        &self,
        project: &str,
        id: &str,
        (src, dst, rel): (&str, &str, &str),
        required: bool,
    ) {
        sqlx::query(
            "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at)
             VALUES($1,$2,1,$3,$4,$5,$6,'active',statement_timestamp())",
        )
        .bind(project)
        .bind(id)
        .bind(src)
        .bind(dst)
        .bind(rel)
        .bind(required)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }
}

pub(crate) struct TicketSpec<'a> {
    project: &'a str,
    id: &'a str,
    key: &'a str,
    epic: &'a str,
    status: &'a str,
    title: &'a str,
    brief: &'a str,
    acceptance: Value,
    archived: bool,
    trashed: bool,
    purged: bool,
    disposition: &'a str,
    duplicate_of: Option<&'a str>,
    tags: Value,
}

impl<'a> TicketSpec<'a> {
    pub(crate) fn with_epic(mut self, epic: &'a str) -> Self {
        self.epic = epic;
        self
    }

    pub(crate) fn in_project(mut self, project: &'a str, epic: &'a str) -> Self {
        self.project = project;
        self.epic = epic;
        self
    }

    pub(crate) fn archived(mut self) -> Self {
        self.archived = true;
        self
    }

    pub(crate) fn trashed(mut self) -> Self {
        self.trashed = true;
        self
    }

    pub(crate) fn purged(mut self) -> Self {
        self.purged = true;
        self
    }
    pub(crate) fn active(
        id: &'a str,
        key: &'a str,
        status: &'a str,
        title: &'a str,
        brief: &'a str,
        acceptance: Value,
    ) -> Self {
        Self {
            project: PROJECT,
            id,
            key,
            epic: EPIC_CAPTURE,
            status,
            title,
            brief,
            acceptance,
            archived: false,
            trashed: false,
            purged: false,
            disposition: "open",
            duplicate_of: None,
            tags: json!([]),
        }
    }
}

async fn seed_base_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    for (proj, prefix, epics) in [
        (
            PROJECT,
            "CL",
            vec![
                (EPIC_CAPTURE, "CL-E1", "Ticket capture and daily work"),
                (EPIC_STORAGE, "CL-E2", "Storage and backups"),
            ],
        ),
        (
            OTHER_PROJECT,
            "BETA",
            vec![(EPIC_BETA, "BETA-E1", "Beta epic")],
        ),
    ] {
        sqlx::query(
            "UPDATE checklist.projects SET key_prefix=$2, agent_rule_changes='allowed',
             details = jsonb_set(COALESCE(details,'{}'::jsonb), '{decisions_revision}', '3'::jsonb, true)
             WHERE id=$1",
        )
        .bind(proj)
        .bind(prefix)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             SELECT $1,name,1,initcap(name),name,pos
             FROM unnest(ARRAY['queued','active','review','done','canceled']) WITH ORDINALITY s(name,pos)",
        )
        .bind(proj)
        .execute(&fixture.pool)
        .await
        .unwrap();
        for (eid, ekey, ename) in epics {
            sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,$3,1,$4)")
                .bind(proj)
                .bind(eid)
                .bind(ekey)
                .bind(ename)
                .execute(&fixture.pool)
                .await
                .unwrap();
        }
    }
}

async fn enroll_pair(fixture: &Fixture) -> (Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = TEST_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl725-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let a = fixture
        .agent(&key, &machine, &binding("cl725-worker-a"))
        .await;
    let b = fixture
        .agent(&key, &machine, &binding("cl725-worker-b"))
        .await;
    (a, b)
}

async fn enroll_alpha_only(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Read);
    approval.all_projects = false;
    approval.workspaces[0].project_id = PROJECT.into();
    approval.workspaces[0].id = "ws-cl725-alpha".into();
    approval.workspaces[0].root_ref = "root-cl725-alpha".into();
    approval.workspaces[0].root_fingerprint = Digest::hash(b"cl725-alpha");
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = TEST_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl725-alpha-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut b = binding("cl725-alpha-only");
    b.workspace_id = "ws-cl725-alpha".into();
    b.root_ref = "root-cl725-alpha".into();
    b.root_fingerprint = Digest::hash(b"cl725-alpha");
    fixture.agent(&key, &machine, &b).await
}

fn binding(conv: &str) -> checklist_domain::identity::BrokerBinding {
    let mut b = native_binding();
    b.provider = "codex".into();
    b.binding_scope = "codex_container".into();
    b.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    b.capabilities = TEST_CAPS.iter().map(|s| (*s).to_owned()).collect();
    b.conversation = conv.into();
    b
}
