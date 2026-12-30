//! Minimal PostgreSQL 19 + HTTPS MCP harness for CL-726 (`work_impact_preview`) tests.

use super::server;
use crate::suite_pass39_cl726::identity_fixture::{
    Fixture, Key, add_other_project_workspace, machine_approval, native_binding,
};
pub(crate) use crate::suite_pass39_cl726::identity_fixture::{OTHER_PROJECT, PROJECT};
pub(crate) use checklist_client::commands::mcp::Mcp;
use checklist_client::{commands::Server, transport::Trust};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) const EPIC_MAIN: &str = "cl726-epic-main";
pub(crate) const EPIC_BETA: &str = "cl726-epic-beta";
pub(crate) const TRIAGE_PASS: &str = "cl726-triage-pass";
pub(crate) const SHARED_STORAGE: &str = "fleet-workspace:shared-cl726";

const IMPACT_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "task_list",
    "task_get",
    "task_context",
    "work_impact_preview",
];

pub(crate) struct Cl726Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) alpha_only: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Cl726Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl726Env {
    pub(crate) async fn start() -> (Self, Mcp, Mcp) {
        let fixture = Fixture::new().await;
        prepare_projects(&fixture).await;
        let (worker_a, worker_b) = enroll_workers(&fixture).await;
        let alpha_only = enroll_single_project(&fixture).await;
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
        let mcp_a = env.client(&env.worker_a);
        let mcp_b = env.client(&env.worker_b);
        (env, mcp_a, mcp_b)
    }

    pub(crate) fn client(&self, caller: &Credentials) -> Mcp {
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        Mcp::new(srv.session(&self.origin, &caller.access_token).unwrap())
    }

    pub(crate) async fn call_ok(&self, mcp: &mut Mcp, args: Value) -> Value {
        self.call_tool(mcp, "work_impact_preview", args, false)
            .await
    }

    pub(crate) async fn call_err(&self, mcp: &mut Mcp, args: Value) -> Value {
        self.call_tool(mcp, "work_impact_preview", args, true).await
    }

    async fn call_tool(&self, mcp: &mut Mcp, name: &str, args: Value, want_err: bool) -> Value {
        let req = json!({
            "jsonrpc": "2.0", "id": 726, "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        let mut resp = mcp.exchange(req).await;
        assert!(
            resp["jsonrpc"] == "2.0" && resp.get("error").is_none(),
            "bad envelope: {resp}"
        );
        let mut res = resp["result"].take();
        assert_eq!(
            res["isError"].as_bool().unwrap_or(false),
            want_err,
            "unexpected isError: {res}"
        );
        res["structuredContent"].take()
    }

    pub(crate) async fn seed_ticket(
        &self,
        project: &str,
        (id, key, status, kind): (&str, &str, &str, &str),
        (title, brief, acc): (&str, &str, Value),
        (rev, acc_rev, flags): (i64, i64, (bool, bool, bool)),
    ) {
        let epic = if project == PROJECT {
            EPIC_MAIN
        } else {
            EPIC_BETA
        };
        let details = json!({"acceptance": acc, "acceptance_revision": acc_rev, "tag_ids": []});
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,archived,trashed,purged,details,updated_at)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'normal','ready',$10,$11,$12,$13,statement_timestamp())",
        )
        .bind(project).bind(id).bind(key).bind(rev).bind(epic).bind(status)
        .bind(title).bind(brief).bind(kind).bind(flags.0).bind(flags.1).bind(flags.2).bind(details)
        .execute(&self.fixture.pool).await.unwrap();
    }

    pub(crate) async fn seed_attempt_with_scope(
        &self,
        project: &str,
        (attempt_id, task_id, session_id, state): (&str, &str, &str, &str),
        scope: Option<(&str, &str, &str)>,
    ) {
        sqlx::query(
            "INSERT INTO checklist.attempts
             (project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation,started_at)
             VALUES($1,$2,2,$3,$4,$4,'implementation',$5,1,statement_timestamp())",
        )
        .bind(project).bind(attempt_id).bind(task_id).bind(session_id).bind(state)
        .execute(&self.fixture.pool).await.unwrap();
        if state == "active" {
            sqlx::query(
                "UPDATE checklist.tickets SET active_attempt_id=$3 WHERE project_id=$1 AND id=$2",
            )
            .bind(project)
            .bind(task_id)
            .bind(attempt_id)
            .execute(&self.fixture.pool)
            .await
            .unwrap();
        }
        let Some((canon, decl, perm)) = scope else {
            return;
        };
        let digest = Digest::hash(canon.as_bytes()).as_bytes().to_vec();
        sqlx::query(
            "INSERT INTO checklist.reservations
             (project_id,attempt_id,ordinal,scope_kind,permission,storage_id,canonical_path,declared_path,path_digest,released_at)
             VALUES($1,$2,0,'file',$3,$4,$5,$6,$7,CASE WHEN $8='active' THEN NULL ELSE statement_timestamp() END)",
        )
        .bind(project).bind(attempt_id).bind(perm).bind(SHARED_STORAGE).bind(canon).bind(decl)
        .bind(&digest).bind(state).execute(&self.fixture.pool).await.unwrap();
        if state == "active" && perm == "write" {
            sqlx::query(
                "INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
                 SELECT r.storage_id,p.prefix_digest,r.project_id,r.attempt_id,r.ordinal
                 FROM checklist.reservations r
                 CROSS JOIN LATERAL checklist.authority_path_prefixes(r.canonical_path) p(prefix_digest)
                 WHERE r.project_id=$1 AND r.attempt_id=$2 AND r.ordinal=0",
            )
            .bind(project).bind(attempt_id).execute(&self.fixture.pool).await.unwrap();
        }
    }

    pub(crate) async fn table_counts(&self) -> Vec<(String, i64)> {
        let queries = [
            ("tickets", "SELECT count(*) FROM checklist.tickets"),
            ("attempts", "SELECT count(*) FROM checklist.attempts"),
            (
                "reservations",
                "SELECT count(*) FROM checklist.reservations",
            ),
            ("batches", "SELECT count(*) FROM checklist.batches"),
            ("manifests", "SELECT count(*) FROM checklist.manifests"),
            (
                "review_requests",
                "SELECT count(*) FROM checklist.review_requests",
            ),
            ("reviews", "SELECT count(*) FROM checklist.reviews"),
            ("findings", "SELECT count(*) FROM checklist.findings"),
            ("attachments", "SELECT count(*) FROM checklist.attachments"),
            (
                "workflow_records",
                "SELECT count(*) FROM checklist.workflow_records",
            ),
            ("worker_jobs", "SELECT count(*) FROM checklist.worker_jobs"),
            ("events", "SELECT count(*) FROM checklist.events"),
        ];
        let mut out = Vec::with_capacity(queries.len());
        for (tbl, sql) in queries {
            let count: i64 = sqlx::query_scalar(sql)
                .fetch_one(&self.fixture.pool)
                .await
                .unwrap();
            out.push((tbl.to_owned(), count));
        }
        out
    }
}

async fn prepare_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(SHARED_STORAGE)
        .execute(&fixture.pool)
        .await
        .unwrap();
    for (proj, prefix, epic, ekey) in [
        (PROJECT, "CL", EPIC_MAIN, "CL-E1"),
        (OTHER_PROJECT, "BETA", EPIC_BETA, "BETA-E1"),
    ] {
        sqlx::query(
            "UPDATE checklist.projects SET key_prefix=$2, agent_rule_changes='allowed' WHERE id=$1",
        )
        .bind(proj)
        .bind(prefix)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             SELECT $1,st,1,initcap(st),st,ord FROM unnest(ARRAY['queued','active','review','done']) WITH ORDINALITY t(st,ord)",
        ).bind(proj).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,$3,1,'Primary Epic')")
            .bind(proj).bind(epic).bind(ekey).execute(&fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'CL-T1',1,'Pass 39')")
        .bind(PROJECT).bind(TRIAGE_PASS).execute(&fixture.pool).await.unwrap();
}

async fn enroll_workers(fixture: &Fixture) -> (Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = IMPACT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl726-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let a = fixture
        .agent(&key, &machine, &agent_binding("cl726-worker-a"))
        .await;
    let b = fixture
        .agent(&key, &machine, &agent_binding("cl726-worker-b"))
        .await;
    (a, b)
}

async fn enroll_single_project(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Read);
    approval.all_projects = false;
    approval.workspaces[0].project_id = PROJECT.into();
    approval.workspaces[0].id = "ws-cl726-alpha".into();
    approval.workspaces[0].root_ref = "root-cl726-alpha".into();
    approval.workspaces[0].root_fingerprint = Digest::hash(b"cl726-alpha");
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = IMPACT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl726-alpha-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut bind = agent_binding("cl726-alpha-only");
    bind.workspace_id = "ws-cl726-alpha".into();
    bind.root_ref = "root-cl726-alpha".into();
    bind.root_fingerprint = Digest::hash(b"cl726-alpha");
    fixture.agent(&key, &machine, &bind).await
}

fn agent_binding(conv: &str) -> checklist_domain::identity::BrokerBinding {
    let mut b = native_binding();
    b.provider = "codex".into();
    b.binding_scope = "codex_container".into();
    b.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    b.capabilities = IMPACT_CAPS.iter().map(|s| (*s).to_owned()).collect();
    b.conversation = conv.into();
    b
}
