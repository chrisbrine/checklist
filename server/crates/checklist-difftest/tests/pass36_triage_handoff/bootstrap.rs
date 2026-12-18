//! Database seeding and seven-session cross-provider enrollment for CL-665.

use crate::identity_fixture::{Fixture, Key, PROJECT, approve_bound_workspace, native_binding};
use checklist_client::commands::Attestor;
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const EPIC_MAIN: &str = "p36-t665-epic";
pub(crate) const TRIAGE_MAIN: &str = "p36-t665-triage-main";
pub(crate) const TRIAGE_PLAN: &str = "p36-t665-triage-plan";
pub(crate) const TRIAGE_OTHER: &str = "p36-t665-triage-other";
pub(crate) const TASK_T1: &str = "p36-t665-t1";
pub(crate) const TASK_T2: &str = "p36-t665-t2";
pub(crate) const TASK_T3: &str = "p36-t665-t3";
pub(crate) const TASK_T4: &str = "p36-t665-t4";
pub(crate) const TASK_T5: &str = "p36-t665-t5";
pub(crate) const TASK_B1: &str = "p36-t665-b1";
pub(crate) const TASK_B2: &str = "p36-t665-b2";
pub(crate) const STORAGE_ID: &str = "fleet-ext4-0000000000000665";
pub(crate) const WORKSPACE_ROOT: &str = "/approved";

const CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "policy_get",
    "task_list",
    "task_get",
    "task_context",
    "task_create",
    "task_edit",
    "task_link",
    "task_transition",
    "task_complete",
    "task_bulk_edit",
    "task_bulk_undo",
    "triage_list",
    "triage_create",
    "triage_edit",
    "triage_orchestrate",
    "triage_overview",
    "triage_parallel_suggest",
    "triage_outcome",
    "group_membership",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_scope_adjust",
    "work_takeover",
    "work_handoff",
    "work_handoff_prepare",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_delegate",
    "work_child_accept",
    "work_reservations_preview",
    "work_wait_list",
    "work_wait_record",
    "wait_notice_prepare",
    "wait_notice_send",
    "work_submit",
    "review_context",
    "review_prepare_assessment",
    "review_evidence_add",
    "review_record",
    "attachment_add",
    "attachment_list",
    "message_send",
    "message_ack",
    "session_inbox",
    "session_list",
    "my_work",
    "changes_list",
    "history_list",
    "command_status",
];

pub(crate) struct HostBundle {
    pub(crate) key: Key,
    pub(crate) pkcs8: Vec<u8>,
    pub(crate) machine: Credentials,
    pub(crate) binding: BrokerBinding,
}

pub(crate) struct Team {
    pub(crate) codex_host: Arc<HostBundle>,
    pub(crate) claude_host: Arc<HostBundle>,
    pub(crate) gemini_host: Arc<HostBundle>,
    pub(crate) coord_a: Credentials,
    pub(crate) coord_b: Credentials,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) worker_b2: Credentials,
    pub(crate) worker_c: Credentials,
    pub(crate) reviewer_r: Credentials,
}

pub(crate) async fn seed_board(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1)")
        .bind(STORAGE_ID)
        .execute(&fixture.pool)
        .await
        .unwrap();
    seed_project_policy_and_statuses(fixture).await;
    seed_epic_and_triages(fixture).await;
    seed_tickets(fixture).await;
}

async fn seed_project_policy_and_statuses(fixture: &Fixture) {
    let policy_sql = "UPDATE checklist.projects
         SET agent_rule_changes='allowed', key_prefix='P36', next_ticket_number=30,
             next_triage_number=10,
             details = COALESCE(details,'{}'::jsonb) || jsonb_build_object(
                 'brief', 'Pass 36 multi-agent Triage survival check.',
                 'policy', COALESCE(details->'policy','{}'::jsonb) ||
                     '{\"allowed_providers\":[\"codex\",\"claude\",\"gemini\"],\"lane_capacities\":{\"build\":1,\"test\":2},\"review_batch_policy\":\"complete_passing_independently\",\"release_set_holds\":false}'::jsonb
             )
         WHERE id=$1";
    let status_sql = "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,s,1,s,s,n
         FROM unnest(ARRAY['queued','active','review','blocked','done','canceled']) WITH ORDINALITY u(s,n)";
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        policy_sql,
        status_sql,
    ] {
        sqlx::query(sql)
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
    }
}

async fn seed_epic_and_triages(fixture: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,$2,'P36-E1',1,'Pass 36 Triage Handoff Epic')",
    )
    .bind(PROJECT)
    .bind(EPIC_MAIN)
    .execute(&fixture.pool)
    .await
    .unwrap();
    for (id, key, name) in [
        (TRIAGE_MAIN, "P36-T1", "Pass 36 Main Triage"),
        (TRIAGE_PLAN, "P36-T2", "Pass 36 Bulk Plan"),
        (TRIAGE_OTHER, "P36-T3", "Pass 36 Intervening Plan"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,$3,1,$4)",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(name)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

async fn seed_tickets(fixture: &Fixture) {
    for (id, key, title, acceptance) in ticket_specs() {
        let details = json!({"acceptance": acceptance, "acceptance_revision": 1});
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,'queued',$5,'CL-665 isolated fixture ticket','work','normal','ready',$6)",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(EPIC_MAIN)
        .bind(title)
        .bind(details)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

fn ticket_specs() -> [(&'static str, &'static str, &'static str, Value); 7] {
    [
        (
            TASK_T1,
            "P36-1",
            "Independent Alpha Task",
            json!(["Alpha unit suite passes"]),
        ),
        (
            TASK_T2,
            "P36-2",
            "Shared Core Primary Task",
            json!([
                "Core serialization check passes",
                "Edge boundary validation passes"
            ]),
        ),
        (
            TASK_T3,
            "P36-3",
            "Conflicting Scope Contender",
            json!(["Contender check passes"]),
        ),
        (
            TASK_T4,
            "P36-4",
            "Waiting Observer Ticket",
            json!(["Observer sync passes"]),
        ),
        (
            TASK_T5,
            "P36-5",
            "Downstream Dependent Ticket",
            json!(["Downstream integration passes"]),
        ),
        (
            TASK_B1,
            "P36-6",
            "Bulk Candidate One",
            json!(["Bulk check one"]),
        ),
        (
            TASK_B2,
            "P36-7",
            "Bulk Candidate Two",
            json!(["Bulk check two"]),
        ),
    ]
}

pub(crate) async fn enroll_team(fixture: &Fixture) -> Team {
    let codex = Arc::new(enroll_host(fixture, "p36-t665-codex", "codex").await);
    let claude = Arc::new(enroll_host(fixture, "p36-t665-claude", "claude").await);
    let gemini = Arc::new(enroll_host(fixture, "p36-t665-gemini", "gemini").await);
    let coord_a = enroll_one(fixture, &claude, "p36-coord-a").await;
    let coord_b = enroll_one(fixture, &gemini, "p36-coord-b").await;
    let worker_a = enroll_one(fixture, &codex, "p36-worker-a").await;
    let worker_b = enroll_one(fixture, &codex, "p36-worker-b").await;
    let worker_b2 = enroll_one(fixture, &codex, "p36-worker-b2").await;
    let worker_c = enroll_one(fixture, &codex, "p36-worker-c").await;
    let reviewer_r = enroll_one(fixture, &claude, "p36-reviewer-r").await;
    Team {
        codex_host: codex,
        claude_host: claude,
        gemini_host: gemini,
        coord_a,
        coord_b,
        worker_a,
        worker_b,
        worker_b2,
        worker_c,
        reviewer_r,
    }
}

async fn enroll_host(fixture: &Fixture, host: &str, provider: &str) -> HostBundle {
    let pkcs8 = Attestor::generate_key().unwrap();
    let key = Key::from_pkcs8(&pkcs8);
    let mut binding = native_binding();
    binding.provider = provider.into();
    binding.binding_scope = format!("{provider}_container");
    binding.workspace_id = format!("{host}-workspace");
    binding.root_ref = format!("{host}-root");
    binding.root_fingerprint = Digest::hash(host.as_bytes());
    binding.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    binding.capabilities = CAPS.iter().map(|c| (*c).to_owned()).collect();
    let mut approval = approve_bound_workspace(&binding, Permission::Write);
    approval.all_projects = true;
    let target = key.target(host, KeyPurpose::MachineAttestation);
    let machine = fixture.enroll_machine_target(&key, target, approval).await;
    HostBundle {
        key,
        pkcs8,
        machine,
        binding,
    }
}

async fn enroll_one(fixture: &Fixture, host: &HostBundle, conversation: &str) -> Credentials {
    let mut binding = host.binding.clone();
    binding.conversation = conversation.into();
    fixture.agent(&host.key, &host.machine, &binding).await
}
