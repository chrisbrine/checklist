//! Database seeding, role enrollment, and catalog invariants for CL-662.

use crate::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_api_registry::registry::catalog_capabilities;
use checklist_domain::identity::{BrokerBinding, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(crate) const EPIC_ID: &str = "p36-sc-epic";
pub(crate) const TRIAGE_ID: &str = "p36-sc-triage";
pub(crate) const TASK_CORE: &str = "p36-sc-task-1";
pub(crate) const TASK_BULK: &str = "p36-sc-task-2";
pub(crate) const TASK_HANDOFF: &str = "p36-sc-task-3";
pub(crate) const TASK_REVIEW: &str = "p36-sc-task-4";

pub(crate) fn assert_live_catalog_invariants(
    combined: &[Value],
    worker: &[Value],
    reviewer: &[Value],
    coordinator: &[Value],
) {
    assert!(
        !combined.is_empty(),
        "live combined catalog must be non-empty"
    );
    let valid_prefixes = ["Work: ", "Coordination: ", "Review: ", "Admin: "];
    for tool in combined {
        let name = tool["name"].as_str().unwrap();
        let desc = tool["description"].as_str().unwrap();
        assert!(
            valid_prefixes.iter().any(|p| desc.starts_with(p)),
            "{name}: missing set label: {desc}"
        );
        let read_only = tool["annotations"]["readOnlyHint"] == true;
        let props = tool["inputSchema"]["properties"].as_object().unwrap();
        assert!(
            props.values().all(|p| p.get("deprecated").is_none()),
            "{name}: deprecated field published"
        );
        if read_only && name != "command_status" {
            assert!(
                !props.contains_key("command_id"),
                "{name}: hidden read command_id published"
            );
        }
        if !read_only && props.contains_key("command_id") {
            let req = tool["inputSchema"]["required"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                !req.contains(&json!("command_id")),
                "{name}: broker catalog must leave command_id optional"
            );
        }
    }
    let has = |list: &[Value], name: &str| list.iter().any(|t| t["name"] == name);
    assert!(
        has(worker, "work_submit")
            && !has(worker, "review_record")
            && !has(worker, "triage_orchestrate")
    );
    assert!(
        has(reviewer, "review_record")
            && !has(reviewer, "work_submit")
            && !has(reviewer, "backup_create")
    );
    assert!(
        has(coordinator, "triage_orchestrate")
            && has(coordinator, "task_bulk_edit")
            && has(coordinator, "batch_submit")
    );
}

pub(crate) fn union_capabilities() -> Vec<String> {
    let mut caps: BTreeSet<&str> = BTreeSet::new();
    for role in ["worker", "reviewer", "orchestrator"] {
        caps.extend(catalog_capabilities(role));
    }
    caps.into_iter().map(str::to_owned).collect()
}

pub(crate) async fn seed_board(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fleet-ext4-0000000000000036') ON CONFLICT DO NOTHING")
        .execute(&fixture.pool).await.unwrap();
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='P36', next_ticket_number=20, next_triage_number=10,
         details = jsonb_set(COALESCE(details,'{}'::jsonb), '{policy}',
         COALESCE(details->'policy','{}'::jsonb) || '{\"allowed_providers\":[\"codex\",\"claude\",\"gemini\"],\"roles\":{\"reviewer\":{\"providers\":[\"codex\",\"claude\",\"gemini\"]}}}'::jsonb, true)
         WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position
         FROM unnest(ARRAY['queued','active','review','blocked','done','canceled']) WITH ORDINALITY s(name,position)",
    ] {
        sqlx::query(sql).bind(PROJECT).execute(&fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'P36-E1',1,'Pass 36 Epic')")
        .bind(PROJECT).bind(EPIC_ID).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'P36-T1',1,'Pass 36 Triage')")
        .bind(PROJECT).bind(TRIAGE_ID).execute(&fixture.pool).await.unwrap();
    for (id, key, title) in [
        (TASK_CORE, "P36-1", "Pass 36 Core Example Ticket"),
        (TASK_BULK, "P36-2", "Pass 36 Bulk Membership Ticket"),
        (TASK_HANDOFF, "P36-3", "Pass 36 Handoff Ticket"),
        (TASK_REVIEW, "P36-4", "Pass 36 Review Ticket"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Pass 36 skill catalog fixture','work','normal','ready',
                    '{\"acceptance\":[\"Verify end-to-end example\"],\"acceptance_revision\":1}'::jsonb)",
        )
        .bind(PROJECT).bind(id).bind(key).bind(EPIC_ID).bind(title)
        .execute(&fixture.pool).await.unwrap();
    }
}

pub(crate) async fn enroll_machine(
    fixture: &Fixture,
    caps: &[String],
) -> (Key, Credentials, BrokerBinding) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = false;
    approval.providers = ["codex".into(), "claude".into(), "gemini".into()].into();
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = caps.iter().cloned().collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("p36-sc-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_container".into();
    binding.conversation = Uuid::new_v4().to_string();
    binding.capabilities = caps.iter().cloned().collect();
    (key, machine, binding)
}

pub(crate) async fn enroll_all_roles(
    fixture: &Fixture,
    ctx: (&Key, &Credentials, &BrokerBinding),
) -> [Credentials; 5] {
    let base_conv = ctx.2.conversation.clone();
    [
        enroll_role(
            fixture,
            ctx,
            &base_conv,
            &["worker", "reviewer", "orchestrator"],
        )
        .await,
        enroll_role(
            fixture,
            ctx,
            &Uuid::new_v4().to_string(),
            &["worker", "reviewer", "orchestrator"],
        )
        .await,
        enroll_role(fixture, ctx, &Uuid::new_v4().to_string(), &["worker"]).await,
        enroll_role(fixture, ctx, &Uuid::new_v4().to_string(), &["reviewer"]).await,
        enroll_role(
            fixture,
            ctx,
            &Uuid::new_v4().to_string(),
            &["worker", "orchestrator"],
        )
        .await,
    ]
}

async fn enroll_role(
    fixture: &Fixture,
    (key, machine, base): (&Key, &Credentials, &BrokerBinding),
    conversation: &str,
    roles: &[&str],
) -> Credentials {
    let mut b = base.clone();
    b.conversation = conversation.into();
    b.roles = roles.iter().map(|r| (*r).to_owned()).collect();
    fixture.agent(key, machine, &b).await
}
