//! Live PostgreSQL 19 + HTTPS MCP fixture for CL-730 packaged-example execution.

use super::server;
use crate::suite_pass40_cl730::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_MAIN: &str = "cl730-epic-main";
pub(crate) const TAG_SEC: &str = "cl730-tag-sec";
pub(crate) const TASK_MAIN: &str = "cl730-task-01";
pub(crate) const TASK_SECOND: &str = "cl730-task-02";
pub(crate) const TASK_TAGGED: &str = "cl730-task-03";
pub(crate) const TRIAGE_MAIN: &str = "cl730-triage-001";

const WORKER_CAPS: &str = "service_info project_list project_resolve task_list task_get \
    task_context task_edit epic_list triage_list triage_overview triage_orchestrate \
    group_membership work_claim work_checkpoint work_submit work_resume my_work \
    changes_list history_list human_request_create policy_get message_send message_ack \
    session_inbox command_status operation_get operation_wait";

const REVIEWER_CAPS: &str = "service_info project_resolve task_get task_context work_claim \
    review_context review_record review_evidence_add command_status operation_get operation_wait";

pub(crate) struct LiveEnv {
    pub(crate) fixture: Fixture,
    pub(crate) worker: Credentials,
    pub(crate) reviewer: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for LiveEnv {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl LiveEnv {
    pub(crate) async fn start() -> Self {
        let fixture = Fixture::new().await;
        seed_project(&fixture).await;
        let worker = enroll_agent(&fixture, "cl730-worker", WORKER_CAPS).await;
        let reviewer = enroll_agent(&fixture, "cl730-reviewer", REVIEWER_CAPS).await;
        let (origin, roots, handle) = server::start(&fixture).await;
        Self {
            fixture,
            worker,
            reviewer,
            origin,
            roots,
            handle,
        }
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let trust = Trust::PemRoots(self.roots.as_bytes());
        let srv = Server::new(&self.origin, trust).expect("mcp server");
        Mcp::new(
            srv.session(&self.origin, &caller.access_token)
                .expect("mcp session"),
        )
    }

    async fn rpc(&self, mcp: &mut Mcp, method: &str, params: Value) -> Value {
        let req = json!({"jsonrpc": "2.0", "id": 730, "method": method, "params": params});
        let resp = mcp.exchange(req).await;
        if let Some(err) = resp.get("error") {
            panic!("MCP {method} failed with JSON-RPC error: {err}");
        }
        resp
    }

    pub(crate) async fn live_schemas(&self, mcp: &mut Mcp) -> BTreeMap<String, Value> {
        let resp = self.rpc(mcp, "tools/list", json!({})).await;
        let mut schemas = BTreeMap::new();
        for entry in resp["result"]["tools"].as_array().expect("published tools") {
            let name = entry["name"].as_str().expect("tool name").to_owned();
            schemas.insert(name, entry["inputSchema"].clone());
        }
        schemas
    }

    async fn call_raw(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        self.rpc(mcp, "tools/call", json!({"name": tool, "arguments": args}))
            .await
    }

    pub(crate) async fn call_measured(
        &self,
        mcp: &mut Mcp,
        tool: &str,
        args: Value,
    ) -> (Value, usize, usize) {
        let reply = self.call_raw(mcp, tool, args).await;
        let res = &reply["result"];
        assert_ne!(res["isError"], true, "{tool} failed: {res}");
        let data = res["structuredContent"].clone();
        let data_bytes = serde_json::to_vec(&data).expect("data json").len();
        let rpc_bytes = serde_json::to_vec(&reply).expect("rpc json").len();
        (data, data_bytes, rpc_bytes)
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        self.call_measured(mcp, tool, args).await.0
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let reply = self.call_raw(mcp, tool, args).await;
        let res = &reply["result"];
        assert_eq!(res["isError"], true, "{tool} expected error: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn seed_attachment(
        &self,
        task_id: &str,
        name: &str,
        text: &str,
    ) -> (String, String) {
        let digest = Digest::hash(text.as_bytes());
        let sha = digest.to_string();
        let obj_id = Uuid::new_v4();
        let att_id = obj_id.to_string();
        let details = json!({
            "author": self.worker.issuer_id,
            "author_session_id": self.worker.issuer_id,
            "origin": "worker"
        });
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,'original',1,1,'fixture',$4,$5,$6,$7,'available',
                statement_timestamp(),statement_timestamp())",
        )
        .bind(obj_id)
        .bind(PROJECT)
        .bind(task_id)
        .bind(&att_id)
        .bind(name)
        .bind(text.len() as i64)
        .bind(digest.as_bytes())
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,
                mode,availability,sha256,size,details)
             VALUES($1,$2,1,$3,$2,$4,'managed','available',$5,$6,$7)",
        )
        .bind(PROJECT)
        .bind(&att_id)
        .bind(task_id)
        .bind(name)
        .bind(digest.as_bytes())
        .bind(text.len() as i64)
        .bind(details)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
                project_id,ticket_id,active)
             VALUES($1,'attachment',$2,'original',$3,$4,true)",
        )
        .bind(obj_id)
        .bind(&att_id)
        .bind(PROJECT)
        .bind(task_id)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        (att_id, sha)
    }

    pub(crate) async fn seed_owner_direction(&self, task_id: &str, body: &str) -> String {
        let (proof_id, cmd_id) = (Uuid::new_v4(), Uuid::new_v4());
        let (msg_id, del_id) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let inc = self.fixture.store.identity().incarnation;
        sqlx::query(
            "WITH p AS (
                INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,
                    command_id,action,project_id,incarnation,payload_digest,key_fingerprint,signature,
                    signed_envelope,admitted_at)
                VALUES($1,'owner-device',1,'fixture-owner',$2,'message_send',$3,$4,
                    decode(repeat('0a',32),'hex'),decode(repeat('0b',32),'hex'),
                    decode(repeat('0c',64),'hex'),'{}'::jsonb,clock_timestamp())
                RETURNING challenge_id
             ), m AS (
                INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,
                    origin,owner_proof_id,kind,effective_audience,body,requires_action,created_at)
                SELECT $3,$5,1,$6,'fixture-owner','owner','owner_verified',p.challenge_id,
                    'direction','all',$7,true,clock_timestamp() FROM p RETURNING id
             )
             INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
                recipient_generation,recipient_role,state,external_outcome,created_at)
             SELECT $3,$8,1,m.id,$9,1,'handler','queued','never_dispatched',clock_timestamp() FROM m",
        )
        .bind(proof_id)
        .bind(cmd_id)
        .bind(PROJECT)
        .bind(inc)
        .bind(&msg_id)
        .bind(task_id)
        .bind(body)
        .bind(&del_id)
        .bind(&self.worker.issuer_id)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        msg_id
    }
}

async fn seed_project(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    let db = &fixture.pool;
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('cl730-ns')")
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "WITH f AS (INSERT INTO checklist.project_work_fences(project_id) VALUES($1)),
         s AS (INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
               SELECT $1,n,1,n,n,pos FROM unnest(ARRAY['queued','active','review','blocked','done'])
               WITH ORDINALITY t(n,pos)),
         p AS (UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='CL730',
               next_ticket_number=100, next_triage_number=200 WHERE id=$1)
         INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,$2,'CL730-E1',1,'Context Reuse Epic')",
    )
    .bind(PROJECT)
    .bind(EPIC_MAIN)
    .execute(db)
    .await
    .unwrap();
    seed_context_blocks(db).await;
    seed_tickets_and_triages(db).await;
}

async fn seed_context_blocks(db: &sqlx::PgPool) {
    let brief = "Project brief documenting scoped read contracts, review gates, and safety rules. "
        .repeat(40);
    let pins = json!([
        {"id":"p-1","title":"Owner rule 1","revision":1,"origin":"human_ui","task_kinds":[],"tag_ids":[],"body":"Universal project workflow rule retained across sessions. ".repeat(48)},
        {"id":"p-2","title":"Owner rule 2","revision":1,"origin":"agent","task_kinds":[],"tag_ids":[],"body":"Second universal decision covering review evidence and rechecks. ".repeat(48)},
        {"id":"p-work","title":"Work rule","revision":1,"origin":"human_ui","task_kinds":["work"],"tag_ids":[],"body":"Implementation decision for standard work tickets. ".repeat(36)},
        {"id":"p-sec","title":"Security tag rule","revision":1,"origin":"human_ui","task_kinds":[],"tag_ids":[TAG_SEC],"body":"Security tag decision applied to security-tagged tickets. ".repeat(24)}
    ]);
    let policy = json!({
        "routing_preset": "shared",
        "allowed_providers": ["codex", "claude", "gemini"],
        "required_gates": ["review"],
        "task_kind_overrides": []
    });
    sqlx::query(
        "UPDATE checklist.projects
         SET context_revision=4, details=COALESCE(details,'{}'::jsonb)||jsonb_build_object(
            'brief',$2,'brief_revision',2,'decisions_revision',6,'pinned_decisions',$3,'policy',$4
         ) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(brief)
    .bind(pins)
    .bind(policy)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_tickets_and_triages(db: &sqlx::PgPool) {
    sqlx::query("INSERT INTO checklist.tags(project_id,id,revision,name,sort_order) VALUES($1,$2,1,'Security',1)")
        .bind(PROJECT)
        .bind(TAG_SEC)
        .execute(db)
        .await
        .unwrap();
    let long_brief =
        "Detailed ticket specification and context for field selection measurement. ".repeat(6);
    let acc =
        json!(["Prove scoped reads reduce serialized payload size without losing visibility"]);
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
         SELECT $1,'cl730-task-'||lpad(n::text,2,'0'),'CL730-'||n,1,$2,'queued',
                'Triage member ticket '||n,$3,'work','high','ready',jsonb_build_object('acceptance',$4)
         FROM generate_series(1,12) n",
    )
    .bind(PROJECT)
    .bind(EPIC_MAIN)
    .bind(&long_brief)
    .bind(&acc)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id) VALUES($1,$2,$3)")
        .bind(PROJECT)
        .bind(TASK_TAGGED)
        .bind(TAG_SEC)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         SELECT $1,'cl730-backlog-'||n,'CL730-'||(20+n),1,$2,'queued',
                'Unrelated ready backlog ticket '||n,'Backlog brief','work','normal','ready'
         FROM generate_series(1,20) n",
    )
    .bind(PROJECT)
    .bind(EPIC_MAIN)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,updated_at,details)
         SELECT $1,'cl730-triage-'||lpad(n::text,3,'0'),'CL730-T'||n,1,'Pass '||n||' · Context batch',n>4,
                statement_timestamp(),statement_timestamp(),jsonb_build_object('purpose','Pass '||n)
         FROM generate_series(1,163) n",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
}

async fn enroll_agent(fixture: &Fixture, label: &str, caps_list: &str) -> Credentials {
    let key = Key::new();
    let root_ref = format!("container-folder:{label}");
    let fp = Digest::hash(root_ref.as_bytes());
    let caps: BTreeSet<String> = caps_list.split_whitespace().map(str::to_owned).collect();
    let mut approval = machine_approval(Permission::Write);
    let ws = &mut approval.workspaces[0];
    (
        ws.id,
        ws.root_ref,
        ws.root_fingerprint,
        ws.binding_scope,
        ws.capabilities,
    ) = (
        format!("{label}-ws"),
        root_ref.clone(),
        fp,
        "codex_container".into(),
        caps.clone(),
    );
    let target = key.target(label, KeyPurpose::MachineAttestation);
    let enrolled = fixture.enroll_machine_target(&key, target, approval).await;
    let binding = BrokerBinding {
        workspace_id: format!("{label}-ws"),
        root_ref,
        root_fingerprint: fp,
        binding_scope: "codex_container".into(),
        roles: ["worker", "reviewer", "orchestrator"]
            .map(str::to_owned)
            .into(),
        capabilities: caps,
        conversation: format!("{label}-conv"),
        ..native_binding()
    };
    fixture.agent(&key, &enrolled, &binding).await
}
