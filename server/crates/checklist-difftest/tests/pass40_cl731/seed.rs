//! Board seeding and team enrollment helpers for CL-731 live PostgreSQL 19 tests.

use super::harness::{
    ALL_CAPS, EPIC_ID, TASK_MSGS, TASK_PARTIAL, TASK_PASS, TASK_RETURN, TASK_TAKEOVER, TASK_TOKEN,
    TASK_WRITER, TRIAGE_ID,
};
use crate::suite_pass40_cl731::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, add_other_project_workspace, machine_approval,
    native_binding,
};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

pub(crate) async fn seed_board(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('cl731-ns')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for proj in [PROJECT, OTHER_PROJECT] {
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
            .bind(proj)
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='CL731',
             next_ticket_number=30 WHERE id=$1",
        )
        .bind(proj)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             SELECT $1,name,1,name,name,position
             FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
        )
        .bind(proj)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'CL731-E1',1,'CL-731 Epic')")
        .bind(PROJECT).bind(EPIC_ID).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'CL731-T1',1,'CL-731 Triage')")
        .bind(PROJECT).bind(TRIAGE_ID).execute(&fixture.pool).await.unwrap();
    seed_tickets(&fixture.pool).await;
}

async fn seed_tickets(pool: &sqlx::PgPool) {
    let tickets: &[(&str, &str, &str, Value)] = &[
        (TASK_WRITER, "CL731-1", "Writer Task", json!(["Item 0"])),
        (TASK_TAKEOVER, "CL731-2", "Takeover Task", json!(["Item 0"])),
        (TASK_TOKEN, "CL731-3", "Lost Token Task", json!(["Item 0"])),
        (TASK_MSGS, "CL731-4", "Request Task", json!(["Item 0"])),
        (
            TASK_PASS,
            "CL731-5",
            "Passing Sibling",
            json!(["Case pass"]),
        ),
        (
            TASK_PARTIAL,
            "CL731-6",
            "Partial Return Task",
            json!(["case_a serialization", "case_b boundary"]),
        ),
        (
            TASK_RETURN,
            "CL731-7",
            "Impl Return Task",
            json!(["Case impl"]),
        ),
    ];
    for (id, key, title, acc) in tickets {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Recovery test brief','work','normal','ready',jsonb_build_object('acceptance',$6))",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(EPIC_ID)
        .bind(title)
        .bind(acc)
        .execute(pool)
        .await
        .unwrap();
    }
}

fn team_binding(conv: &str, roles: &[&str]) -> BrokerBinding {
    let mut b = native_binding();
    b.binding_scope = "cl731-ns".into();
    b.roles = roles.iter().map(|r| (*r).to_owned()).collect();
    b.capabilities = ALL_CAPS.iter().map(|c| (*c).to_owned()).collect();
    b.conversation = conv.into();
    b
}

pub(crate) async fn enroll_primary_team(
    fixture: &Fixture,
) -> (Credentials, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = "cl731-ns".into();
    approval.workspaces[0].capabilities = ALL_CAPS.iter().map(|c| (*c).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl731-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let a = fixture
        .agent(
            &key,
            &machine,
            &team_binding("cl731-a", &["worker", "reviewer"]),
        )
        .await;
    let b = fixture
        .agent(&key, &machine, &team_binding("cl731-b", &["worker"]))
        .await;
    let c = fixture
        .agent(
            &key,
            &machine,
            &team_binding("cl731-coord", &["worker", "orchestrator"]),
        )
        .await;
    let r = fixture
        .agent(&key, &machine, &team_binding("cl731-rev", &["reviewer"]))
        .await;
    (a, b, c, r)
}

pub(crate) async fn enroll_container_worker(
    fixture: &Fixture,
    (machine_id, ws_id, root_ref, conv): (&str, &str, &str, &str),
    all_projects: bool,
    revoke_ws: bool,
) -> Credentials {
    let key = Key::new();
    let fp = Digest::hash(root_ref.as_bytes());
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = all_projects;
    let ws = &mut approval.workspaces[0];
    ws.id = ws_id.into();
    ws.root_ref = root_ref.into();
    ws.root_fingerprint = fp;
    ws.binding_scope = "codex_container".into();
    ws.capabilities = ALL_CAPS.iter().map(|c| (*c).to_owned()).collect();
    if all_projects {
        add_other_project_workspace(&mut approval);
        let second = approval.workspaces.last_mut().unwrap();
        second.binding_scope = "codex_container".into();
        second.capabilities = ALL_CAPS.iter().map(|c| (*c).to_owned()).collect();
    }
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target(machine_id, KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut b = team_binding(conv, &["worker"]);
    b.workspace_id = ws_id.into();
    b.root_ref = root_ref.into();
    b.root_fingerprint = fp;
    b.binding_scope = "codex_container".into();
    let creds = fixture.agent(&key, &machine, &b).await;
    if revoke_ws {
        sqlx::query(
            "UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1",
        )
        .bind(&creds.issuer_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
    creds
}
