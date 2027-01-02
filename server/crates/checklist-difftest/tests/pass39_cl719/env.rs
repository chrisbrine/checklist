//! Shared PostgreSQL 19 + live HTTPS MCP fixture for Pass 39 CL-719 tests.

use super::server;
use crate::suite_pass39_cl719::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, add_other_project_workspace, machine_approval,
    native_binding,
};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_A: &str = "cl719-epic-a";
pub(crate) const EPIC_B: &str = "cl719-epic-b";
pub(crate) const TAG_SEC: &str = "cl719-tag-sec";
pub(crate) const TAG_PERF: &str = "cl719-tag-perf";
pub(crate) const TASK_WORK: &str = "cl719-task-work";
pub(crate) const TASK_TAGGED: &str = "cl719-task-tagged";
pub(crate) const TASK_BUG: &str = "cl719-task-bug";
pub(crate) const TASK_PLANNED: &str = "cl719-task-planned";
pub(crate) const TASK_OTHER: &str = "cl719-task-other";
pub(crate) const TRIAGE_ACTIVE: &str = "cl719-triage-001";
pub(crate) const TRIAGE_ARCHIVED: &str = "cl719-triage-010";
pub(crate) const FOLDER_WS_ID: &str = "cl719-folder-ws";

const CAPS: &str = "service_info project_list project_resolve task_list task_get task_context \
    task_create task_edit epic_list triage_list triage_orchestrate work_claim work_checkpoint \
    project_edit work_handoff_prepare work_handoff_offer work_handoff_accept work_release review_context work_resume my_work policy_get policy_apply message_send message_ack session_inbox \
    command_status operation_get operation_wait";

pub(crate) struct Cl719Env {
    pub(crate) fixture: Fixture,
    pub(crate) folder_worker: Credentials,
    pub(crate) workspace_worker: Credentials,
    pub(crate) fallback_worker: Credentials,
    pub(crate) ambiguous_worker: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) origin: String,
    pub(crate) roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Cl719Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl719Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_projects(&fixture).await;
        let (folder_worker, workspace_worker, fallback_worker, ambiguous_worker, worker_b) =
            enroll_workers(&fixture).await;
        let (origin, roots, handle) = server::start(&fixture).await;
        Self {
            fixture,
            folder_worker,
            workspace_worker,
            fallback_worker,
            ambiguous_worker,
            worker_b,
            origin,
            roots,
            handle,
        }
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let trust = Trust::PemRoots(self.roots.as_bytes());
        Mcp::new(
            Server::new(&self.origin, trust)
                .expect("test server")
                .session(&self.origin, &caller.access_token)
                .expect("test session"),
        )
    }

    pub(crate) async fn raw_rpc(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        mcp.exchange(payload).await
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let reply = self.raw_rpc(mcp, name, args).await;
        expect_tool_result(name, &reply, true)
    }

    pub(crate) async fn call_measured(
        &self,
        mcp: &mut Mcp,
        name: &str,
        args: Value,
    ) -> (Value, usize, usize) {
        let reply = self.raw_rpc(mcp, name, args).await;
        let data = expect_tool_result(name, &reply, false);
        (
            data.clone(),
            serde_json::to_vec(&data).expect("encode data").len(),
            serde_json::to_vec(&reply).expect("encode reply").len(),
        )
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        self.call_measured(mcp, name, args).await.0
    }

    pub(crate) async fn insert_owner_direction(
        &self,
        task_id: &str,
        recipient: &str,
        body: &str,
    ) -> String {
        let (proof_id, cmd_id) = (Uuid::new_v4(), Uuid::new_v4());
        let (msg_id, del_id) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let incarnation = self.fixture.store.identity().incarnation;
        sqlx::query(
            "WITH p AS (
                 INSERT INTO checklist.owner_proofs
                 (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
                  incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
                 VALUES($1,'owner-device',1,'fixture-owner',$2,'message_send',$3,$4,
                        decode(repeat('0b',32),'hex'),decode(repeat('0c',32),'hex'),
                        decode(repeat('0d',64),'hex'),'{}'::jsonb,clock_timestamp())
                 RETURNING challenge_id
             ), m AS (
                 INSERT INTO checklist.messages
                 (project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,
                  effective_audience,body,requires_action,created_at)
                 SELECT $3,$5,1,$6,'fixture-owner','owner','owner_verified',p.challenge_id,
                        'direction','all',$7,true,clock_timestamp()
                 FROM p
                 RETURNING id
             )
             INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_role,state,external_outcome,created_at)
             SELECT $3,$8,1,m.id,$9,1,'handler','queued','never_dispatched',clock_timestamp()
             FROM m",
        )
        .bind(proof_id)
        .bind(cmd_id)
        .bind(PROJECT)
        .bind(incarnation)
        .bind(&msg_id)
        .bind(task_id)
        .bind(body)
        .bind(&del_id)
        .bind(recipient)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        msg_id
    }
}

async fn seed_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    let db = &fixture.pool;
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(db)
        .await
        .unwrap();
    for (project, prefix, epic) in [(PROJECT, "CL719", EPIC_A), (OTHER_PROJECT, "OTHER", EPIC_B)] {
        sqlx::query(
            "WITH f AS (
                 INSERT INTO checklist.project_work_fences(project_id) VALUES($1)
             ), s AS (
                 INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
                 SELECT $1,name,1,name,name,position
                 FROM unnest(ARRAY['queued','active','review','blocked','done'])
                      WITH ORDINALITY t(name,position)
             ), p AS (
                 UPDATE checklist.projects
                 SET agent_rule_changes='allowed', key_prefix=$2,
                     next_ticket_number=100, next_triage_number=200
                 WHERE id=$1
             )
             INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES($1,$3,$4,1,'CL-719 Epic')",
        )
        .bind(project)
        .bind(prefix)
        .bind(epic)
        .bind(format!("{prefix}-E1"))
        .execute(db)
        .await
        .unwrap();
    }
    seed_project_context(db).await;
    seed_tags_and_tickets(db).await;
    seed_triages(db).await;
}

async fn seed_project_context(db: &sqlx::PgPool) {
    let brief =
        "Checklist architectural brief covering startup bounds, review gates, and authority. "
            .repeat(35);
    let pins = json!([
        {"id":"pin-all-1","title":"Universal rule 1","revision":1,"origin":"human_ui","task_kinds":[],"tag_ids":[],"body":"Universal owner rule for every ticket in Checklist. ".repeat(45)},
        {"id":"pin-all-2","title":"Universal rule 2","revision":1,"origin":"agent","task_kinds":[],"tag_ids":[],"body":"Second universal decision detailing round checks and evidence hygiene. ".repeat(45)},
        {"id":"pin-work","title":"Work kind rule","revision":1,"origin":"human_ui","task_kinds":["work"],"tag_ids":[],"body":"Work ticket implementation decision applied to work tasks. ".repeat(35)},
        {"id":"pin-sec","title":"Security tag rule","revision":1,"origin":"human_ui","task_kinds":[],"tag_ids":[TAG_SEC],"body":"Security tag decision applied only to security-tagged tickets. ".repeat(25)},
        {"id":"pin-bug","title":"Bug kind rule","revision":1,"origin":"human_ui","task_kinds":["bug"],"tag_ids":[],"body":"Bug reproduction decision applied only to bug tickets. ".repeat(25)}
    ]);
    let policy = json!({
        "routing_preset": "shared",
        "allowed_providers": ["codex", "claude", "gemini"],
        "required_gates": ["review"],
        "task_kind_overrides": [{"kind": "bug", "required_gates": ["review", "human_approval"]}]
    });
    sqlx::query(
        "UPDATE checklist.projects
         SET context_revision=3, details=COALESCE(details,'{}'::jsonb)||jsonb_build_object(
             'brief',$2,'brief_revision',2,'decisions_revision',5,'pinned_decisions',$3,'policy',$4
         ) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(&brief)
    .bind(pins)
    .bind(policy)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_tags_and_tickets(db: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO checklist.tags(project_id,id,revision,name,sort_order)
         VALUES($1,$2,1,'Security',2),($1,$3,1,'Performance',1)",
    )
    .bind(PROJECT)
    .bind(TAG_SEC)
    .bind(TAG_PERF)
    .execute(db)
    .await
    .unwrap();
    for (id, key, kind, title) in [
        (TASK_WORK, "CL719-1", "work", "Primary work ticket"),
        (
            TASK_TAGGED,
            "CL719-2",
            "work",
            "Tagged security work ticket",
        ),
        (TASK_BUG, "CL719-3", "bug", "Bug ticket with override"),
        (TASK_PLANNED, "CL719-4", "work", "Planned assigned ticket"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Concrete brief',$6,'high','ready')",
        )
        .bind(PROJECT).bind(id).bind(key).bind(EPIC_A).bind(title).bind(kind)
        .execute(db).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id) VALUES($1,$2,$3),($1,$2,$4)")
        .bind(PROJECT).bind(TASK_TAGGED).bind(TAG_SEC).bind(TAG_PERF)
        .execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         SELECT $1,'cl719-sugg-'||n,'CL719-'||(10+n),1,$2,'queued','Ready backlog ticket '||n,'Suggestion brief','work','normal','ready'
         FROM generate_series(1,25) n",
    )
    .bind(PROJECT).bind(EPIC_A).execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         VALUES($1,$2,'OTHER-1',1,$3,'queued','Other project task','Cross-project brief','work','normal','ready')",
    )
    .bind(OTHER_PROJECT).bind(TASK_OTHER).bind(EPIC_B).execute(db).await.unwrap();
}

async fn seed_triages(db: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,updated_at,details)
         SELECT $1,'cl719-triage-'||lpad(n::text,3,'0'),'CL719-T'||n,1,'Pass '||n||' · Work batch',n>4,
                statement_timestamp(),statement_timestamp(),jsonb_build_object('purpose','Pass '||n)
         FROM generate_series(1,163) n",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
}

type WorkerSpec<'a> = (&'a str, &'a str, &'a str, &'a str, bool, &'a str);

async fn enroll_workers(
    fixture: &Fixture,
) -> (
    Credentials,
    Credentials,
    Credentials,
    Credentials,
    Credentials,
) {
    let f_root = format!("container-folder:{}", "a".repeat(64));
    let b_root = format!("container-folder:{}", "b".repeat(64));
    let c = "codex_container";
    let specs: [WorkerSpec<'_>; 5] = [
        (
            "cl719-folder-m",
            FOLDER_WS_ID,
            &f_root,
            c,
            true,
            "cl719-folder-conv",
        ),
        (
            "cl719-ws-m",
            "cl719-native-ws",
            "native-workspace-root",
            "local_mac",
            true,
            "cl719-ws-conv",
        ),
        (
            "cl719-single-m",
            "cl719-single-ws",
            "single-home-root",
            c,
            false,
            "cl719-single-conv",
        ),
        (
            "cl719-ambig-m",
            "cl719-ambig-ws",
            "ambig-home-root",
            c,
            true,
            "cl719-ambig-conv",
        ),
        ("cl719-b-m", "cl719-b-ws", &b_root, c, true, "cl719-b-conv"),
    ];
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        out.push(enroll_custom(fixture, spec).await);
    }
    let mut it = out.into_iter();
    (
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
    )
}

async fn enroll_custom(
    fixture: &Fixture,
    (machine, ws_id, root_ref, scope, all_projects, conv): WorkerSpec<'_>,
) -> Credentials {
    let key = Key::new();
    let fp = Digest::hash(root_ref.as_bytes());
    let caps: std::collections::BTreeSet<String> =
        CAPS.split_whitespace().map(str::to_owned).collect();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = all_projects;
    let ws = &mut approval.workspaces[0];
    (
        ws.id,
        ws.root_ref,
        ws.root_fingerprint,
        ws.binding_scope,
        ws.capabilities,
    ) = (
        ws_id.into(),
        root_ref.into(),
        fp,
        scope.into(),
        caps.clone(),
    );
    if all_projects {
        add_other_project_workspace(&mut approval);
        let other = approval.workspaces.last_mut().unwrap();
        other.id = format!("{ws_id}-other");
        other.root_ref = format!("{ws_id}-other-root");
        other.root_fingerprint = Digest::hash(other.root_ref.as_bytes());
    }
    let target = key.target(machine, KeyPurpose::MachineAttestation);
    let enrolled = fixture.enroll_machine_target(&key, target, approval).await;
    let binding = BrokerBinding {
        workspace_id: ws_id.into(),
        root_ref: root_ref.into(),
        root_fingerprint: fp,
        binding_scope: scope.into(),
        roles: ["worker", "reviewer", "orchestrator"]
            .map(str::to_owned)
            .into(),
        capabilities: caps,
        conversation: conv.into(),
        ..native_binding()
    };
    fixture.agent(&key, &enrolled, &binding).await
}

fn expect_tool_result(name: &str, reply: &Value, expect_error: bool) -> Value {
    assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
    assert!(reply.get("error").is_none(), "{name} rpc error: {reply}");
    let result = &reply["result"];
    if expect_error {
        assert_eq!(result["isError"], true, "{name} expected error: {result}");
    } else {
        assert_ne!(result["isError"], true, "{name} failed: {result}");
    }
    result["structuredContent"].clone()
}
