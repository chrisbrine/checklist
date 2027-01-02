//! Shared PostgreSQL 19 + MCP fixture for Pass 33 parallel coordination tests.

use super::server;
pub(crate) use crate::suite_pass33::identity_fixture::{OTHER_PROJECT, PROJECT};
use crate::suite_pass33::identity_fixture::{
    Fixture, Key, add_other_project_workspace, machine_approval, native_binding,
};
pub(crate) use checklist_client::commands::mcp::Mcp;
use checklist_client::{commands::Server, transport::Trust};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) const EPIC_A: &str = "p33-epic-a";
pub(crate) const EPIC_B: &str = "p33-epic-b";
pub(crate) const TRIAGE_A: &str = "p33-triage-a";
pub(crate) const TRIAGE_A_SECOND: &str = "p33-triage-a-second";
pub(crate) const TRIAGE_B: &str = "p33-triage-b";
pub(crate) const TRIAGE_EMPTY: &str = "p33-triage-empty";
pub(crate) const TRIAGE_ARCHIVED: &str = "p33-triage-archived";
pub(crate) const TASK_A1: &str = "p33-task-a1";
pub(crate) const TASK_A2: &str = "p33-task-a2";
pub(crate) const TASK_A3: &str = "p33-task-a3";
pub(crate) const TASK_A4_DRAFT: &str = "p33-task-a4";
pub(crate) const TASK_A5_DONE: &str = "p33-task-a5";
pub(crate) const TASK_B1: &str = "p33-task-b1";

const COORD_CAPS: &[&str] = &[
    "epic_list", "task_find_related", "service_info", "project_list", "project_resolve", "project_edit", "policy_get",
    "policy_preview", "policy_apply", "task_list", "task_get", "task_context", "task_create",
    "task_link", "task_transition", "task_complete", "triage_list", "triage_create",
    "triage_edit", "triage_orchestrate", "triage_overview", "triage_parallel_suggest",
    "triage_outcome", "group_membership", "work_claim", "work_checkpoint", "work_release",
    "work_scope_adjust", "work_takeover", "work_handoff_offer", "work_handoff_accept",
    "work_handoff", "work_handoff_prepare", "work_reservations_preview", "work_wait_list",
    "work_wait_record", "wait_notice_prepare", "wait_notice_send", "work_submit",
    "attachment_add", "review_record", "review_context", "my_work", "changes_list",
    "history_list", "human_request_create", "message_send", "message_ack", "session_inbox",
    "session_list", "command_status",
];

pub(crate) struct Pass33Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) worker_alpha_only: Credentials,
    pub(crate) worker_beta_only: Credentials,
    pub(crate) codex_key: Key,
    pub(crate) codex_machine: Credentials,
    origin: String,
    roots: String,
    handle: JoinHandle<()>,
}

impl Drop for Pass33Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Pass33Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_projects(&fixture).await;
        let (codex_key, codex_machine, worker_a, worker_b) = enroll_shared_workers(&fixture).await;
        let worker_alpha_only = enroll_single_project_worker(&fixture, PROJECT, "p33-alpha-only").await;
        let worker_beta_only = enroll_single_project_worker(&fixture, OTHER_PROJECT, "p33-beta-only").await;
        let (origin, roots, handle) = server::start(&fixture).await;
        Self {
            fixture, worker_a, worker_b, worker_alpha_only, worker_beta_only,
            codex_key, codex_machine, origin, roots, handle,
        }
    }

    pub(crate) async fn new_pair() -> (Self, Mcp, Mcp) {
        let env = Self::new().await;
        let mcp_a = env.mcp(&env.worker_a);
        let mcp_b = env.mcp(&env.worker_b);
        (env, mcp_a, mcp_b)
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    pub(crate) async fn raw_call(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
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

    pub(crate) async fn reenroll_worker_b(&self) -> Credentials {
        let binding = codex_binding("p33-worker-b");
        self.fixture.agent(&self.codex_key, &self.codex_machine, &binding).await
    }

    pub(crate) async fn claim_ticket(
        &self, mcp: &mut Mcp, project: &str, task_id: &str, file_scopes: Value, lane_scopes: Value,
    ) -> (String, String, i64) {
        let task = self.ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id})).await;
        let expected_revision = task["revision"].as_i64().unwrap();
        let reply = self.ok(mcp, "work_claim", json!({
            "project_id": project, "task_id": task_id, "phase": "implementation",
            "expected_revision": expected_revision, "file_scopes": file_scopes, "lane_scopes": lane_scopes
        })).await;
        let updated = self.ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id})).await;
        (
            reply["data"]["id"].as_str().unwrap().to_owned(),
            reply["data"]["claim_token"].as_str().unwrap().to_owned(),
            updated["revision"].as_i64().unwrap(),
        )
    }

    pub(crate) async fn add_to_triage(&self, mcp: &mut Mcp, project: &str, triage_id: &str, task_id: &str) {
        let list = self.ok(mcp, "triage_list", json!({"project_id": project, "triage_id": triage_id})).await;
        let rev = list["groups"][0]["revision"].as_i64().unwrap();
        let task = self.ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id})).await;
        let trev = task["revision"].as_i64().unwrap();
        self.ok(mcp, "group_membership", json!({
            "project_id": project, "group_id": triage_id, "task_id": task_id,
            "action": "add", "expected_revision": rev, "expected_task_revision": trev
        })).await;
    }

    pub(crate) async fn insert_file_reservation(
        &self, project: &str, attempt: &str, ordinal: i32, (perm, storage, path): (&str, &str, &str),
    ) {
        let digest = Digest::hash(path.as_bytes());
        sqlx::query(
            "INSERT INTO checklist.reservations
             (project_id,attempt_id,ordinal,scope_kind,permission,storage_id,canonical_path,declared_path,path_digest)
             VALUES($1,$2,$3,'file',$4,$5,$6,$6,$7)",
        )
        .bind(project).bind(attempt).bind(ordinal).bind(perm).bind(storage).bind(path)
        .bind(digest.as_bytes().to_vec())
        .execute(&self.fixture.pool).await.unwrap();
        if perm == "write" {
            sqlx::query(
                "INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
                 SELECT r.storage_id,p.prefix_digest,r.project_id,r.attempt_id,r.ordinal
                   FROM checklist.reservations r CROSS JOIN LATERAL checklist.authority_path_prefixes(r.canonical_path) p(prefix_digest)
                  WHERE r.project_id=$1 AND r.attempt_id=$2 AND r.ordinal=$3",
            )
            .bind(project).bind(attempt).bind(ordinal).execute(&self.fixture.pool).await.unwrap();
        }
    }

    pub(crate) async fn seed_managed_attachment(
        &self, project: &str, task_id: &str, author: &str, (name, text, extra): (&str, &str, Value),
    ) -> (String, String) {
        let digest = Digest::hash(text.as_bytes());
        let sha = digest.to_string();
        let obj_id = uuid::Uuid::new_v4();
        let att_id = obj_id.to_string();
        let mut details = json!({"author": author, "author_session_id": author, "origin": "worker"});
        if let (Some(dst), Some(src)) = (details.as_object_mut(), extra.as_object()) {
            dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
                object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,'original',1,1,'fixture',$4,$5,$6,$7,'available',statement_timestamp(),statement_timestamp())",
        )
        .bind(obj_id).bind(project).bind(task_id).bind(&att_id).bind(name).bind(text.len() as i64).bind(digest.as_bytes())
        .execute(&self.fixture.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,details)
             VALUES($1,$2,1,$3,$2,$4,'managed','available',$5,$6,$7)",
        )
        .bind(project).bind(&att_id).bind(task_id).bind(name).bind(digest.as_bytes()).bind(text.len() as i64).bind(details)
        .execute(&self.fixture.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
             VALUES($1,'attachment',$2,'original',$3,$4,true)",
        )
        .bind(obj_id).bind(&att_id).bind(project).bind(task_id)
        .execute(&self.fixture.pool).await.unwrap();
        (att_id, sha)
    }

    pub(crate) async fn submit_with_report(
        &self, mcp: &mut Mcp, project: &str, task_id: &str, (att_id, tok): (&str, &str), report: &str,
    ) -> (String, String, Value) {
        let (artifact_id, sha) = self.seed_managed_attachment(project, task_id, &self.worker_a.issuer_id, ("report.md", report, json!({}))).await;
        let ctx = self.ok(mcp, "task_context", json!({"project_id": project, "task_id": task_id})).await;
        let ev_ref = json!({"artifact_id": artifact_id, "sha256": sha});
        let sub = self.ok(mcp, "work_submit", json!({
            "project_id": project, "attempt_id": att_id, "claim_token": tok,
            "expected_revision": ctx["task"]["revision"], "direction_cursor": ctx["direction_cursor"],
            "acceptance_revision": ctx["task"]["acceptance_revision"],
            "evidence_manifest": {
                "kind": "artifact",
                "artifact_refs": [ev_ref],
                "checks": [{"name": "pass33", "result": "passed"}]
            },
            "acceptance_evidence": [{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": artifact_id, "sha256": sha}]}]
        })).await["data"].clone();
        (
            sub["manifest_id"].as_str().unwrap().to_owned(),
            sub["review_request_ids"][0].as_str().unwrap().to_owned(),
            ev_ref,
        )
    }

    pub(crate) async fn record_pass_verdict(
        &self, mcp: &mut Mcp, project: &str, target: (&str, &str, &str),
        claim: (&str, &str, &str), release_set: Option<&str>,
    ) {
        self.record_verdict(mcp, project, target, claim, ("pass", release_set, None)).await;
    }

    pub(crate) async fn record_verdict(
        &self, mcp: &mut Mcp, project: &str, (task_id, rr_id, manifest_id): (&str, &str, &str),
        (claim_id, claim_tok, reviewer_id): (&str, &str, &str),
        (verdict, release_set, finding_desc): (&str, Option<&str>, Option<&str>),
    ) {
        let extra = json!({"evidence_class": "reviewer_report", "review_attempt_id": claim_id, "target_manifest_id": manifest_id});
        let (rev_att, rev_sha) = self.seed_managed_attachment(project, task_id, reviewer_id, ("review.md", "Review report", extra)).await;
        let rctx = self.ok(mcp, "review_context", json!({
            "project_id": project, "task_id": task_id, "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
        })).await;
        let contract = &rctx["review_contract"];
        let ev = json!([{"artifact_id": rev_att, "sha256": rev_sha}]);
        let item_res = if verdict == "pass" { "pass" } else { "fail" };
        let acceptance: Vec<Value> = contract["acceptance"].as_array().unwrap().iter().map(|a| json!({
            "requirement_id": a["id"], "result": item_res, "rationale": "Checked in PG 19 test", "evidence_refs": ev
        })).collect();
        let proj_reqs: Vec<Value> = contract["project_requirements"].as_array().unwrap().iter().map(|r| json!({
            "requirement_id": r["id"], "result": "pass", "rationale": "Satisfied", "evidence_refs": ev
        })).collect();
        let mut args = json!({
            "project_id": project, "attempt_id": claim_id, "claim_token": claim_tok,
            "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review", "verdict": verdict,
            "final_report": "Verified verdict", "direction_cursor": rctx["direction_cursor"],
            "checks": [{"name": "independent_review", "result": if verdict == "pass" { "passed" } else { "failed" }, "evidence_refs": ev}],
            "review_assessment": {
                "target_manifest_id": manifest_id, "contract_sha256": contract["sha256"],
                "acceptance": acceptance, "project_requirements": proj_reqs,
                "evidence_refs": ev, "instruction_coverage": contract["project_instruction_refs"],
                "all_applicable_project_requirements_assessed": true, "additional_requirements": []
            }
        });
        if let Some(rs) = release_set {
            args["release_set"] = json!(rs);
            args["hold_reason"] = json!("Held for coordinated release");
        }
        if let Some(desc) = finding_desc {
            args["reason"] = json!(desc);
            args["findings"] = json!([{"client_ref": "p33-f1", "description": desc, "severity": "blocking", "category": "correctness"}]);
        }
        self.ok(mcp, "review_record", args).await;
    }

    pub(crate) async fn claim_review(
        &self, mcp: &mut Mcp, project: &str, task_id: &str, rr_id: &str, manifest_id: &str,
    ) -> (String, String) {
        let task = self.ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id})).await;
        let rev = task["revision"].as_i64().unwrap();
        let claim = self.ok(mcp, "work_claim", json!({
            "project_id": project, "task_id": task_id, "phase": "review", "expected_revision": rev,
            "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
        })).await["data"].clone();
        (claim["id"].as_str().unwrap().to_owned(), claim["claim_token"].as_str().unwrap().to_owned())
    }

    pub(crate) async fn link_prereq(&self, mcp: &mut Mcp, project: &str, task: &str, target: &str, required: bool) {
        let t = self.ok(mcp, "task_get", json!({"project_id": project, "task_id": task})).await;
        self.ok(mcp, "task_link", json!({
            "project_id": project, "task_id": task, "expected_revision": t["revision"],
            "action": "add", "relation": "depends_on", "target_task_id": target, "required": required
        })).await;
    }

    pub(crate) async fn seed_ready_ticket(&self, project: &str, id: &str, key: &str, title: &str, acceptance: Value) {
        let details = json!({"acceptance": acceptance, "acceptance_revision": 1});
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Seeded Pass 33 brief','work','normal','ready',$6)",
        )
        .bind(project).bind(id).bind(key).bind(EPIC_A).bind(title).bind(details)
        .execute(&self.fixture.pool).await.unwrap();
    }
}

async fn seed_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool).await.unwrap();
    for spec in [
        (PROJECT, EPIC_A, TRIAGE_A, TASK_A1, "Alpha Primary Ticket"),
        (OTHER_PROJECT, EPIC_B, TRIAGE_B, TASK_B1, "Beta Isolated Ticket"),
    ] {
        seed_one_project(fixture, spec).await;
    }
    for (id, key, status, readiness, title) in [
        (TASK_A2, "SHARED-2", "queued", "ready", "Alpha Waiting Target"),
        (TASK_A3, "SHARED-3", "queued", "ready", "Alpha Secondary Target"),
        (TASK_A4_DRAFT, "SHARED-4", "queued", "draft", "Alpha Draft Ticket"),
        (TASK_A5_DONE, "SHARED-5", "queued", "ready", "Alpha Completed Ticket"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,$5,$6,'Seeded Pass 33 brief','work','normal',$7,'{\"acceptance\":[\"Verify behavior\"],\"acceptance_revision\":1}'::jsonb)",
        )
        .bind(PROJECT).bind(id).bind(key).bind(EPIC_A).bind(status).bind(title).bind(readiness)
        .execute(&fixture.pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived)
         VALUES($1,$2,'SHARED-T2',1,'Empty Triage',false),
               ($1,$3,'SHARED-T3',1,'Archived Triage',true),
               ($1,$4,'SHARED-T4',1,'Reviewer Second Triage',false)",
    )
    .bind(PROJECT).bind(TRIAGE_EMPTY).bind(TRIAGE_ARCHIVED).bind(TRIAGE_A_SECOND)
    .execute(&fixture.pool).await.unwrap();
}

async fn seed_one_project(fixture: &Fixture, (project, epic, triage, task, title): (&str, &str, &str, &str, &str)) {
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='SHARED', next_ticket_number=20, next_triage_number=10,
         details = jsonb_set(COALESCE(details,'{}'::jsonb), '{policy}', COALESCE(details->'policy','{}'::jsonb) || '{\"lane_capacities\":{\"build\":1,\"test\":2},\"release_set_holds\":true}'::jsonb, true) WHERE id=$1",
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
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
         VALUES($1,$2,'SHARED-1',1,$3,'queued',$4,'Seeded Pass 33 brief','work','normal','ready','{\"acceptance\":[\"Verify behavior\"],\"acceptance_revision\":1}'::jsonb)",
    )
    .bind(project).bind(task).bind(epic).bind(title)
    .execute(&fixture.pool).await.unwrap();
}

async fn enroll_shared_workers(fixture: &Fixture) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = COORD_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_machine_target(&key, key.target("p33-codex-machine", KeyPurpose::MachineAttestation), approval)
        .await;
    let worker_a = fixture.agent(&key, &machine, &codex_binding("p33-worker-a")).await;
    let worker_b = fixture.agent(&key, &machine, &codex_binding("p33-worker-b")).await;
    (key, machine, worker_a, worker_b)
}

async fn enroll_single_project_worker(fixture: &Fixture, project: &str, name: &str) -> Credentials {
    let key = Key::new();
    let ws_id = format!("ws-{name}");
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = false;
    approval.workspaces[0].project_id = project.into();
    approval.workspaces[0].id = ws_id.clone();
    approval.workspaces[0].root_ref = format!("root-{name}");
    approval.workspaces[0].root_fingerprint = Digest::hash(name.as_bytes());
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = COORD_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(&key, key.target(name, KeyPurpose::MachineAttestation), approval)
        .await;
    let mut binding = codex_binding(name);
    binding.workspace_id = ws_id;
    binding.root_ref = format!("root-{name}");
    binding.root_fingerprint = Digest::hash(name.as_bytes());
    fixture.agent(&key, &machine, &binding).await
}

fn codex_binding(conversation: &str) -> checklist_domain::identity::BrokerBinding {
    let mut binding = native_binding();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker", "reviewer", "orchestrator"].into_iter().map(str::to_owned).collect();
    binding.capabilities = COORD_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = conversation.into();
    binding
}
